// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a history adapter's failure says, without ever carrying a secret.

use std::time::Duration;

/// Why an adapter could not fetch a page.
///
/// Every message names the platform and the failure, never a credential or
/// content: platform error text is passed through [`scrub`] before it is kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    /// The platform refused the credential (expired, revoked, wrong scope).
    #[error("{platform} refused the credential: {detail}")]
    Auth {
        /// The platform.
        platform: &'static str,
        /// The platform's reason (`invalid_auth`, `401 Unauthorized`).
        detail: String,
    },
    /// The platform kept throttling the adapter past its retry budget.
    #[error("{platform} kept rate limiting after {attempts} attempts")]
    RateLimited {
        /// The platform.
        platform: &'static str,
        /// The attempts made.
        attempts: u32,
        /// The wait the platform asked for last, when it said.
        retry_after: Option<Duration>,
    },
    /// The platform (or the export) answered with data the adapter cannot
    /// read.
    #[error("{platform} answered with data the adapter cannot read: {detail}")]
    Malformed {
        /// The platform.
        platform: &'static str,
        /// What did not parse.
        detail: String,
    },
    /// The platform answered with an error status the adapter does not retry.
    #[error("{platform} answered {status}: {detail}")]
    Status {
        /// The platform.
        platform: &'static str,
        /// The HTTP status or the platform's error code.
        status: String,
        /// The platform's reason.
        detail: String,
    },
    /// The platform could not be reached.
    #[error("could not reach {platform}: {detail}")]
    Transport {
        /// The platform.
        platform: &'static str,
        /// The transport's reason.
        detail: String,
    },
    /// The credential signs in as another account than the configured one,
    /// so its history would land in the wrong partition.
    #[error(
        "the {platform} credential signs in as account {actual}, not the configured {expected}"
    )]
    AccountMismatch {
        /// The platform.
        platform: &'static str,
        /// The configured (`account`) id.
        expected: String,
        /// The id the platform reported.
        actual: String,
    },
    /// The account's configuration cannot run (a missing credential, a
    /// helper that is not available).
    #[error("{0}")]
    Config(String),
    /// A local export or store could not be read.
    #[error("reading the {platform} export failed: {detail}")]
    Io {
        /// The platform.
        platform: &'static str,
        /// The reason, with the path.
        detail: String,
    },
}

impl AdapterError {
    /// A stable token for the failure kind, for the sync outcome.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Auth { .. } => "auth",
            Self::RateLimited { .. } => "rate-limited",
            Self::Malformed { .. } => "malformed",
            Self::Status { .. } => "status",
            Self::Transport { .. } => "transport",
            Self::AccountMismatch { .. } => "account-mismatch",
            Self::Config(_) => "config",
            Self::Io { .. } => "io",
        }
    }

    /// The error as the history store's adapter seam carries it:
    /// `<kind>: <message>` ([`split_adapter_error`] takes it apart again).
    pub fn into_seam(self) -> String {
        format!("{}: {self}", self.kind())
    }

    /// A malformed-data error.
    pub fn malformed(platform: &'static str, detail: impl std::fmt::Display) -> Self {
        Self::Malformed {
            platform,
            detail: scrub(&detail.to_string()),
        }
    }
}

/// The kind and message of an error string from the adapter seam
/// (`HistoryError::Adapter`); `("adapter", text)` when it has no kind.
pub fn split_adapter_error(text: &str) -> (&str, &str) {
    const KINDS: &[&str] = &[
        "auth",
        "rate-limited",
        "malformed",
        "status",
        "transport",
        "account-mismatch",
        "config",
        "io",
    ];
    match text.split_once(": ") {
        Some((kind, rest)) if KINDS.contains(&kind) => (kind, rest),
        _ => ("adapter", text),
    }
}

/// The most characters of platform-supplied text an error keeps.
const MAX_DETAIL_CHARS: usize = 200;

/// Platform-supplied text made safe for an error: the secrets the shared
/// detectors recognize blanked (an API that echoes the token it was sent must
/// not put it in a log), control characters removed, and the length bounded.
pub fn scrub(text: &str) -> String {
    let blanked = ah_domain_types::secret_patterns::blank_secrets(text);
    // The token shapes of the platforms these adapters call, which the shared
    // detectors do not all know: Slack (`xoxp-`, `xoxb-`, …), GitHub
    // (`ghp_`, `gho_`, `ghs_`, `github_pat_`), Google OAuth access tokens
    // (`ya29.`).
    const TOKEN_PREFIXES: &[&str] = &[
        "xoxp-",
        "xoxb-",
        "xoxa-",
        "xoxe-",
        "xoxr-",
        "xoxs-",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "ya29.",
    ];
    let blanked: String = blanked
        .split_inclusive(char::is_whitespace)
        .map(|word| {
            let trimmed = word.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            if TOKEN_PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix)) {
                let tail = if word.ends_with(char::is_whitespace) {
                    " "
                } else {
                    ""
                };
                format!("[redacted]{tail}")
            } else {
                word.to_string()
            }
        })
        .collect();
    let mut out: String = blanked
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_DETAIL_CHARS)
        .collect();
    if blanked.chars().count() > MAX_DETAIL_CHARS {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seam round-trips the kind, and a scrubbed detail keeps no secret
    /// the shared detectors know and no control character.
    #[test]
    fn errors_cross_the_seam_without_secrets() {
        let error = AdapterError::Auth {
            platform: "slack",
            detail: "invalid_auth".to_string(),
        };
        let seam = error.into_seam();
        assert_eq!(
            split_adapter_error(&seam),
            ("auth", "slack refused the credential: invalid_auth")
        );
        assert_eq!(
            split_adapter_error("no kind here"),
            ("adapter", "no kind here")
        );
        let token = format!("sk-{}", "a".repeat(40));
        let scrubbed = scrub(&format!("echo {token}\nnext"));
        assert!(!scrubbed.contains(&token), "{scrubbed}");
        assert!(!scrubbed.contains('\n'));
        assert!(scrub(&"x".repeat(1000)).chars().count() <= MAX_DETAIL_CHARS + 1);
    }
}
