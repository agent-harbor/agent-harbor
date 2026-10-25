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

/// Every normalized form of the prompt the handler inspects.
///
/// The handler decodes repeatedly before matching, so a single decode is not
/// enough to predict its verdict.
fn normalized_forms(prompt: &str) -> Vec<String> {
    let lowered = prompt.to_lowercase();
    let once = percent_decode(&lowered);
    let twice = percent_decode(&once);

    let mut forms = vec![lowered, once];
    if !forms.contains(&twice) {
        forms.push(twice);
    }
    forms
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

    for form in normalized_forms(prompt) {
        // `.env` is rejected at a word boundary, so "environment" is fine but
        // ".env" and ".env.local" are not.
        if let Some(position) = form.find(".env") {
            let after = form[position + 4..].chars().next();
            if after.is_none_or(|c| !c.is_alphanumeric()) {
                return Err(DeeplinkRejection::EnvReference);
            }
        }

        for (name, tokens) in SECURITY_PATTERNS {
            if contains_in_order(&form, tokens) {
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
