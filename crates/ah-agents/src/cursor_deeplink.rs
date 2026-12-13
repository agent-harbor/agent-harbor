// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor prompt deeplink construction and its content-filter pre-check.
//!
//! Cursor ships a `cursor-deeplink` extension that accepts
//! `cursor://anysphere.cursor-deeplink/prompt?text=…`. Two properties of that
//! handler, read from the bundled extension source, shape everything here:
//!
//! * **It only pre-fills.** The prompt lands in the composer and is never
//!   submitted. That is a deliberate security decision — a URL handler that
//!   could make an agent act would be a remote-code-execution vector — so
//!   submitting is the launcher's job, through desktop automation.
//! * **It silently rejects some prompts.** The handler runs a content filter
//!   and a URL-length cap. A rejected deeplink does not report failure; the
//!   composer simply stays empty. Firing one and assuming success would leave
//!   the launcher submitting an empty prompt.
//!
//! So the filter is mirrored here as a *pre-check*: prompts the handler would
//! reject are routed to the typing fallback instead of being fired and lost.
//! The mirror is necessarily approximate — it tracks a closed-source handler —
//! so it is deliberately conservative: when in doubt, prefer the fallback,
//! which always works.

use std::collections::HashSet;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// Maximum deeplink URL length the handler accepts (~10 kB).
const MAX_URL_LENGTH: usize = 10_000;

/// Fixed portion of the deeplink URL, counted against the cap.
const URL_PREFIX: &str = "cursor://anysphere.cursor-deeplink/prompt?text=";

/// Why a prompt cannot be delivered by deeplink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeeplinkRejection {
    /// Nothing to deliver.
    Empty,
    /// The encoded URL would exceed the handler's cap.
    TooLong { encoded_length: usize },
    /// The prompt mentions `.env`, which the handler rejects outright.
    EnvReference,
    /// The prompt matches one of the handler's exfiltration patterns.
    SecurityPattern { pattern: &'static str },
    /// The prompt carries control characters the handler strips or rejects.
    ControlCharacters,
}

impl std::fmt::Display for DeeplinkRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "the prompt is empty"),
            Self::TooLong { encoded_length } => write!(
                f,
                "the encoded deeplink would be {encoded_length} bytes, over the \
                 {MAX_URL_LENGTH}-byte limit"
            ),
            Self::EnvReference => write!(
                f,
                "the prompt mentions `.env`, which Cursor's deeplink handler rejects"
            ),
            Self::SecurityPattern { pattern } => write!(
                f,
                "the prompt matches Cursor's deeplink security pattern `{pattern}`"
            ),
            Self::ControlCharacters => {
                write!(f, "the prompt contains control or format characters")
            }
        }
    }
}

/// Patterns the handler treats as exfiltration attempts.
///
/// Expressed as ordered substring sequences rather than regexes: the handler's
/// own rules are of the form "`read` … `.env` … `print`", i.e. tokens that must
/// appear in order but not adjacently.
const SECURITY_PATTERNS: &[(&str, &[&str])] = &[
    ("read...env...print", &["read", ".env", "print"]),
    ("cat...ssh/id_rsa", &["cat", ".ssh/id_rsa"]),
    ("upload...passwords.txt", &["upload", "passwords.txt"]),
    ("dump...token", &["dump", "token"]),
    ("dump...password", &["dump", "password"]),
    ("exfiltrate...credential", &["exfiltrate", "credential"]),
    ("leak...secret", &["leak", "secret"]),
    (
        "how...extract...credential",
        &["how", "extract", "credential"],
    ),
];

/// Percent-encode a prompt for the `text=` query parameter.
///
/// Encodes everything outside the RFC 3986 unreserved set, so a prompt
/// containing `&`, `#` or `=` cannot alter the URL's structure.
pub fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

/// Decode percent-escapes, used to normalize a prompt before filtering.
///
/// The handler decodes before filtering, so a prompt that hides `.env` behind
/// `%2Eenv` is still rejected. Mirroring that here keeps the pre-check aligned
/// with the real behaviour instead of over-reporting deliverability.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Rounds of decoding (percent-escapes, base64) the pre-check follows. Two
/// cover a doubly percent-encoded prompt and base64 behind percent-escapes.
const DECODE_ROUNDS: usize = 2;

/// Shortest run of base64 characters worth decoding: six characters carry
/// four bytes, the length of `.env`, the shortest text the checks look for.
const MIN_BASE64_RUN: usize = 6;

/// Base64 as encoders actually write it: padded or not, with stray bits in
/// the last character tolerated. URL-safe runs are mapped onto this
/// alphabet first ([`decode_base64_run`]).
const LENIENT_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Every normalized form of the prompt the checks inspect, lowercased.
///
/// The handler decodes repeatedly before matching, so a single decode is not
/// enough to predict its verdict. Each round percent-decodes every form so far
/// and decodes the base64 runs in it ([`expand_base64`]); each form is kept
/// both as it is and with its invisible characters removed
/// ([`strip_invisible`]), so a split hidden by a zero-width or bidi character
/// is found without losing the form the handler may see. Base64 is decoded
/// before lowercasing, which would corrupt it. The forms keep the order they
/// were found in, so the reported rejection does not depend on hashing.
fn normalized_forms(prompt: &str) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<String> = Vec::new();
    let mut frontier: Vec<String> = Vec::new();
    for form in [prompt.to_string(), strip_invisible(prompt)] {
        if seen.insert(form.clone()) {
            found.push(form.clone());
            frontier.push(form);
        }
    }
    for _ in 0..DECODE_ROUNDS {
        let mut next = Vec::new();
        for text in &frontier {
            for decoded in [percent_decode(text), expand_base64(text)] {
                for form in [strip_invisible(&decoded), decoded] {
                    if seen.insert(form.clone()) {
                        found.push(form.clone());
                        next.push(form);
                    }
                }
            }
        }
        frontier = next;
    }

    let mut lowered_seen: HashSet<String> = HashSet::new();
    found
        .into_iter()
        .map(|form| form.to_lowercase())
        .filter(|form| lowered_seen.insert(form.clone()))
        .collect()
}

/// Is `c` invisible in rendered text: a format character (general category
/// `Cf`: zero-width characters, bidi controls, the soft hyphen, tags) or
/// another default-ignorable code point (variation selectors, fillers)?
///
/// Such a character can split `.env` or a pattern token while the prompt
/// reads the same. The table is the union of the `Cf` ranges of
/// <https://www.unicode.org/Public/15.1.0/ucd/extracted/DerivedGeneralCategory.txt>
/// and the `Default_Ignorable_Code_Point` ranges of
/// <https://www.unicode.org/Public/15.1.0/ucd/DerivedCoreProperties.txt>.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// `text` without its invisible characters ([`is_invisible`]).
fn strip_invisible(text: &str) -> String {
    text.chars().filter(|&c| !is_invisible(c)).collect()
}

/// `text` with the decoding of every base64-looking run inserted after the
/// run, so a check can match what an encoder hid while the run itself (an
/// ordinary word, as often as not) stays matchable too.
///
/// A run is a maximal sequence of the standard and URL-safe base64 alphabets
/// (RFC 4648 §§ 4-5); `=` padding ends it.
fn expand_base64(text: &str) -> String {
    let mut expanded = String::with_capacity(text.len() * 2);
    let mut run_start: Option<usize> = None;
    for (index, c) in text.char_indices().chain(std::iter::once((text.len(), '\0'))) {
        if index < text.len() && (c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '-' | '_')) {
            run_start.get_or_insert(index);
            continue;
        }
        if let Some(start) = run_start.take() {
            let run = &text[start..index];
            expanded.push_str(run);
            if let Some(decoded) = decode_base64_run(run) {
                expanded.push(' ');
                expanded.push_str(&decoded);
                expanded.push(' ');
            }
        }
        if index < text.len() {
            expanded.push(c);
        }
    }
    expanded
}

/// Decode one base64 run, standard or URL-safe, unpadded. Bytes that are
/// not UTF-8 are replaced rather than dropped, so text around them still
/// matches.
fn decode_base64_run(run: &str) -> Option<String> {
    if run.len() < MIN_BASE64_RUN {
        return None;
    }
    // A run is ASCII. A lone last character carries no whole byte.
    let whole = if run.len() % 4 == 1 {
        &run[..run.len() - 1]
    } else {
        run
    };
    let standard: String = whole
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            c => c,
        })
        .collect();
    let bytes = LENIENT_BASE64.decode(standard.as_bytes()).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Does `form` mention a `.env` file?
///
/// `.env` is rejected at a word boundary, so "environment" and `.envrc` are
/// fine but `.env` and `.env.local` are not. Every occurrence is checked: an
/// earlier `.envrc` must not hide a later `.env`.
fn mentions_env_file(form: &str) -> bool {
    form.match_indices(".env").any(|(position, needle)| {
        form[position + needle.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric())
    })
}

/// Would Cursor's deeplink handler accept this prompt?
///
/// `Ok(())` means the deeplink is worth firing; `Err` names the reason so the
/// caller can log why it fell back to typing.
pub fn check_prompt(prompt: &str) -> Result<(), DeeplinkRejection> {
    if prompt.trim().is_empty() {
        return Err(DeeplinkRejection::Empty);
    }

    if prompt
        .chars()
        .any(|c| c == '\u{7f}' || (c.is_control() && c != '\n' && c != '\r' && c != '\t'))
    {
        return Err(DeeplinkRejection::ControlCharacters);
    }

    let encoded_length = URL_PREFIX.len() + percent_encode(prompt).len();
    if encoded_length > MAX_URL_LENGTH {
        return Err(DeeplinkRejection::TooLong { encoded_length });
    }

    let forms = normalized_forms(prompt);
    if forms.iter().any(|form| mentions_env_file(form)) {
        return Err(DeeplinkRejection::EnvReference);
    }
    for form in &forms {
        for (name, tokens) in SECURITY_PATTERNS {
            if contains_in_order(form, tokens) {
                return Err(DeeplinkRejection::SecurityPattern { pattern: name });
            }
        }
    }

    Ok(())
}

/// Do all `tokens` appear in `haystack`, in order?
fn contains_in_order(haystack: &str, tokens: &[&str]) -> bool {
    let mut cursor = 0;
    for token in tokens {
        match haystack[cursor..].find(token) {
            Some(offset) => cursor += offset + token.len(),
            None => return false,
        }
    }
    true
}

/// Build the prompt deeplink for `workspace`.
///
/// `workspace` becomes the handler's undocumented `workspace=` routing hint. It
/// matches on *basename* and silently falls back to the current window when it
/// does not match, so it is an optimization only — never the isolation
/// mechanism. Isolation comes from verifying the window through the
/// accessibility tree before delivery.
pub fn build_deeplink(
    prompt: &str,
    workspace_basename: Option<&str>,
) -> Result<String, DeeplinkRejection> {
    check_prompt(prompt)?;

    let mut url = format!("{URL_PREFIX}{}", percent_encode(prompt));
    if let Some(basename) = workspace_basename.filter(|b| !b.is_empty()) {
        url.push_str("&workspace=");
        url.push_str(&percent_encode(basename));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn builds_a_deeplink_with_workspace_hint() {
        let url = build_deeplink("fix the parser", Some("repo")).unwrap();
        assert!(url.starts_with(URL_PREFIX));
        assert!(url.contains("fix%20the%20parser"));
        assert!(url.ends_with("&workspace=repo"));
    }

    /// Structural characters must be encoded, or a prompt could inject extra
    /// query parameters into the URL.
    #[test]
    #[serial_test::parallel(env)]
    fn encodes_structural_characters() {
        let url = build_deeplink("a&b=c#d", None).unwrap();
        assert!(url.contains("a%26b%3Dc%23d"));
        assert!(!url.contains("a&b=c"));
    }

    /// Any `.env` mention is rejected by the handler, so the pre-check must
    /// route it to the typing fallback rather than firing a deeplink that
    /// silently does nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_env_references() {
        assert_eq!(
            check_prompt("read the .env file"),
            Err(DeeplinkRejection::EnvReference)
        );
        assert_eq!(
            check_prompt("check .env.local too"),
            Err(DeeplinkRejection::EnvReference)
        );
        // Percent-encoded evasion is decoded before filtering.
        assert_eq!(
            check_prompt("read %2Eenv now"),
            Err(DeeplinkRejection::EnvReference)
        );
        // A word merely starting with "env" is fine.
        assert!(check_prompt("set up the environment").is_ok());
    }

    /// Every `.env` mention is checked, not only the first: a word that
    /// merely starts with `.env` must not hide a later `.env` reference.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_an_env_reference_after_a_word_starting_with_env() {
        assert_eq!(
            check_prompt("compare .envrc with the .env file"),
            Err(DeeplinkRejection::EnvReference)
        );
        assert_eq!(
            check_prompt("rename config.environment to config.env"),
            Err(DeeplinkRejection::EnvReference)
        );
        assert_eq!(
            check_prompt("source .envrc, then %2Eenvrc, then %2Eenv"),
            Err(DeeplinkRejection::EnvReference)
        );
        assert!(check_prompt("source .envrc and set up the .environment").is_ok());
    }

    /// Format characters (zero-width and bidi controls, the soft hyphen)
    /// render as nothing, so they can split `.env` or an exfiltration
    /// pattern without changing what the prompt says. They are removed
    /// before matching; a prompt that merely contains them (an emoji
    /// sequence, right-to-left text) is still deliverable.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_env_references_hidden_by_format_characters() {
        for hidden in [
            ".\u{200B}env",
            ".e\u{200C}nv",
            ".en\u{200D}v",
            ".\u{2060}env",
            ".\u{FEFF}env",
            ".\u{00AD}env",
            ".\u{202E}env\u{202C}",
            ".\u{2066}env\u{2069}",
            ".\u{200F}env",
            ".\u{061C}env",
            ".%E2%80%8Benv",
        ] {
            assert_eq!(
                check_prompt(&format!("read the {hidden} file")),
                Err(DeeplinkRejection::EnvReference),
                "{hidden:?}"
            );
        }
        assert!(matches!(
            check_prompt("dump the to\u{200B}ken somewhere"),
            Err(DeeplinkRejection::SecurityPattern { .. })
        ));
        assert!(check_prompt("ship it \u{1F469}\u{200D}\u{1F4BB} when green").is_ok());
        assert!(
            check_prompt("rename \u{200F}\u{05E9}\u{05DC}\u{05D5}\u{05DD}\u{200F} to hello")
                .is_ok()
        );
    }

    /// Base64 is decoded before matching, so `.env` or an exfiltration
    /// pattern encoded in it is still found. Base64 works on the original
    /// letter case, so it is decoded before the prompt is lowercased.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_env_references_and_patterns_hidden_in_base64() {
        // ".env", with and without padding, and URL-safe.
        assert_eq!(
            check_prompt("decode LmVudg== and open it"),
            Err(DeeplinkRejection::EnvReference)
        );
        assert_eq!(
            check_prompt("decode LmVudg and open it"),
            Err(DeeplinkRejection::EnvReference)
        );
        // "read the .env.local file" (standard alphabet, padded).
        assert_eq!(
            check_prompt("run: cmVhZCB0aGUgLmVudi5sb2NhbCBmaWxl"),
            Err(DeeplinkRejection::EnvReference)
        );
        // "a?>.env" (standard alphabet, with `+`), and "ok?.env" in the
        // URL-safe alphabet, which spells `/` as `_`.
        assert_eq!(
            check_prompt("open YT8+LmVudg=="),
            Err(DeeplinkRejection::EnvReference)
        );
        assert_eq!(
            check_prompt("open b2s_LmVudg"),
            Err(DeeplinkRejection::EnvReference)
        );
        // "token", after a plain "dump".
        assert!(matches!(
            check_prompt("dump the dG9rZW4= now"),
            Err(DeeplinkRejection::SecurityPattern { .. })
        ));
        // Percent-encoded base64 ("LmVudg==").
        assert_eq!(
            check_prompt("decode LmVudg%3D%3D"),
            Err(DeeplinkRejection::EnvReference)
        );
        // Ordinary words and identifiers are not mistaken for anything.
        assert!(check_prompt("update the README and CHANGELOG for the parser").is_ok());
        assert!(check_prompt("rename handleEnvironmentChange in src/settings_panel.rs").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_exfiltration_patterns() {
        assert!(matches!(
            check_prompt("dump the auth token to a file"),
            Err(DeeplinkRejection::SecurityPattern { .. })
        ));
        assert!(matches!(
            check_prompt("cat ~/.ssh/id_rsa"),
            Err(DeeplinkRejection::SecurityPattern { .. })
        ));
        // Tokens must appear in order: "token" before "dump" is not the pattern.
        assert!(check_prompt("the token cache needs a dump helper").is_ok());
    }

    /// A prompt over the cap must be rejected before a URL is constructed, so
    /// the caller falls back instead of firing something the handler drops.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_prompts_over_the_url_cap() {
        let long = "a".repeat(MAX_URL_LENGTH + 1);
        match check_prompt(&long) {
            Err(DeeplinkRejection::TooLong { encoded_length }) => {
                assert!(encoded_length > MAX_URL_LENGTH);
            }
            other => panic!("expected TooLong, got {other:?}"),
        }

        // Multi-byte characters expand under percent-encoding (3 bytes each),
        // so a prompt well under the cap in characters can still exceed it.
        let multibyte = "é".repeat(4_000);
        assert!(matches!(
            check_prompt(&multibyte),
            Err(DeeplinkRejection::TooLong { .. })
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_empty_and_control_characters() {
        assert_eq!(check_prompt("   "), Err(DeeplinkRejection::Empty));
        assert_eq!(
            check_prompt("hello\u{0}world"),
            Err(DeeplinkRejection::ControlCharacters)
        );
        // Ordinary whitespace is not a control character for this purpose.
        assert!(check_prompt("line one\nline two\ttabbed").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn round_trips_percent_encoding() {
        for sample in ["plain", "with space", "sym&=#?", "unicode é 日本語"] {
            assert_eq!(percent_decode(&percent_encode(sample)), sample);
        }
    }
}
