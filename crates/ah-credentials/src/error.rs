// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the credentials management system

use std::path::PathBuf;
use thiserror::Error;

/// Result type alias for credentials operations
pub type Result<T> = std::result::Result<T, Error>;

/// Errors that can occur during credentials management operations
#[derive(Debug, Error)]
pub enum Error {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML parsing error: {0}")]
    Toml(#[from] toml::de::Error),

    #[error("TOML serialization error: {0}")]
    TomlSerialize(#[from] toml::ser::Error),

    #[error("JSON parsing error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Validation error: {0}")]
    Validation(String),

    #[error("Account not found: {0}")]
    AccountNotFound(String),

    #[error("Account already exists: {0}")]
    AccountExists(String),

    #[error("Invalid account name: {0}")]
    InvalidAccountName(String),

    #[error("Invalid agent type: {0}")]
    InvalidAgentType(String),

    #[error("Duplicate alias: {0}")]
    DuplicateAlias(String),

    #[error("Permission denied: {0}")]
    PermissionDenied(PathBuf),

    #[error("Directory not accessible: {0}")]
    DirectoryNotAccessible(PathBuf),

    #[error("File corruption detected: {0}")]
    FileCorruption(PathBuf),

    #[error("Encryption error: {0}")]
    Encryption(String),

    #[error("Credential scope violation: {0}")]
    ScopeViolation(String),

    #[error("Agent profile is not onboarding-safe: {0}")]
    ProfileUnsafe(String),

    #[error("Login-flow automation error: {0}")]
    LoginFlow(String),

    /// The provider's sign-in cannot be completed by automation (no headless
    /// login, an unsatisfiable challenge, or an automated browser the vendor
    /// refuses), so the operator must sign in themselves in a real browser
    /// window (M2 Gemini; escalation surfaces are M6). Kept apart from
    /// [`Error::LoginFlow`] so a caller can raise the escalation instead of
    /// retrying. The text never carries page content.
    #[error("Operator login required: {0}")]
    OperatorLoginRequired(String),

    /// A mid-session credential hot-swap could not proceed on a proven-safe path
    /// for this agent, so AH fails closed and surfaces a typed halt rather than
    /// risk a wrong impersonation (M5, per-agent Capability Model).
    #[error("Credential hot-swap failed closed: {0}")]
    HotSwapFailClosed(String),

    /// A usage-limit reset action (M11 reset adapter) could not be triggered
    /// against the provider (or the hermetic mock). Carries a secret-free
    /// description of the transport/protocol failure.
    #[error("Usage-limit reset failed: {0}")]
    UsageReset(String),

    /// A [`crate::email_link::LoginLinkInbox`] produced no login link: nothing
    /// is held yet, the held mail was refused, the inbox is unavailable, or
    /// the held mail was sealed under another replica's key. Kept structured
    /// (rather than flattened into [`Error::LoginFlow`]) so a caller can tell
    /// "wait and poll again" from "this login is gone" from "retry on a
    /// correctly keyed replica" (the take route of
    /// `specs/Email-Login-Link-Forwarding.md` "Production Login-Mailbox
    /// Entry Point"). Its text never carries mail content.
    #[error("login mailbox: {0}")]
    Inbox(crate::email_link::InboxError),

    /// `ah accounts enable` without `--force` refused: the account's record
    /// is a live automatic read of the provider that still says the account
    /// may not be used ([`crate::standing::enable_standing`],
    /// `specs/Account-Onboarding.md` § `enable`). Carries the read (state,
    /// source and time; no free text), so the caller can name it.
    #[error(
        "the provider's latest automatic read ({} at {} ms) still says {}; enable with force to \
         override it",
        .0.source,
        .0.since_ms,
        .0.state
    )]
    LiveAutomaticRead(crate::standing::LiveAutomaticRead),
}

impl Error {
    /// A fixed, secret-free classification of this failure, safe to render into
    /// user-facing output and logs.
    ///
    /// [`Error`]'s own `Display` renders its *source*, and several sources
    /// embed the bytes that caused the failure. `Error::Toml` is the proven
    /// case: [`toml::de::Error`] quotes the offending line of `accounts.toml`
    /// verbatim (`1 | secret = …`), and that line can itself be a secret. The
    /// same hazard applies to [`Error::Json`] and to [`Error::Validation`],
    /// whose JSON-schema diagnostics quote the rejected instance value.
    ///
    /// Commit `3d48bd312` established that this crate's errors must therefore
    /// not be rendered into user-facing output or logs.
    /// [`crate::CredentialReferenceError`] is the existing safe projection, but
    /// it collapses every store failure into a single `Unavailable` bucket —
    /// which is right for a recovery blocker and too coarse for a diagnostic
    /// such as `ah health`, where "the file is malformed" and "you cannot read
    /// the file" call for different repairs.
    ///
    /// This is that missing middle: the *variant* (and, for I/O, the
    /// [`std::io::ErrorKind`]) is derived from the failure mode, never from
    /// file content, so it carries the actionable half of the diagnostic with
    /// none of the disclosure. The returned strings are `&'static str` by
    /// construction — there is no formatting path through which caller data
    /// could reach them.
    pub fn public_classification(&self) -> &'static str {
        // Deliberately exhaustive with no wildcard arm: a new variant must fail
        // to compile here so that whoever adds it decides what it may disclose,
        // rather than inheriting a default that might render its payload.
        match self {
            Self::Io(error) => match error.kind() {
                std::io::ErrorKind::NotFound => "not found",
                std::io::ErrorKind::PermissionDenied => "permission denied",
                _ => "I/O error",
            },
            Self::Toml(_) => "malformed TOML",
            Self::TomlSerialize(_) => "TOML serialization error",
            Self::Json(_) => "malformed JSON",
            Self::Config(_) => "configuration error",
            Self::Validation(_) => "schema validation failure",
            Self::AccountNotFound(_) => "account not found",
            Self::AccountExists(_) => "account already exists",
            Self::InvalidAccountName(_) => "invalid account name",
            Self::InvalidAgentType(_) => "invalid agent type",
            Self::DuplicateAlias(_) => "duplicate alias",
            Self::PermissionDenied(_) => "permission denied",
            Self::DirectoryNotAccessible(_) => "directory not accessible",
            Self::FileCorruption(_) => "file corruption detected",
            Self::Encryption(_) => "encryption error",
            Self::ScopeViolation(_) => "credential scope violation",
            Self::ProfileUnsafe(_) => "agent profile not onboarding-safe",
            Self::LoginFlow(_) => "login-flow automation error",
            Self::OperatorLoginRequired(_) => "operator login required",
            Self::HotSwapFailClosed(_) => "credential hot-swap failed closed",
            Self::UsageReset(_) => "usage-limit reset failed",
            Self::Inbox(_) => "login mailbox error",
            Self::LiveAutomaticRead(_) => "refused over a live automatic read",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `public_classification` must disclose nothing about the input that
    /// caused the failure, while `Display` demonstrably does.
    ///
    /// The second half is the point: it keeps this test honest about *why*
    /// callers must not render [`Error`]. If `toml::de::Error` ever stopped
    /// quoting the offending line, this would fail and tell the reader the
    /// hazard has changed rather than silently leaving a now-pointless rule in
    /// place.
    ///
    /// Asserted over the whole rendering, not line by line: the decoder
    /// diagnostic is multi-line and puts the offending source on a
    /// continuation line, so a per-line check passes while the secret is
    /// present.
    #[test]
    fn public_classification_withholds_what_display_reveals() {
        let error: Error = toml::from_str::<crate::types::AccountRegistry>(
            "secret = classification-secret-canary INVALID",
        )
        .expect_err("fixture must fail to parse")
        .into();

        let rendered = format!("{error}");
        assert!(
            rendered.contains("classification-secret-canary"),
            "the fixture no longer demonstrates the leak this rule exists for: {rendered}"
        );
        assert_eq!(error.public_classification(), "malformed TOML");
        assert!(
            !error.public_classification().contains("canary"),
            "the classification leaked the parser input"
        );

        // A classification that cannot tell failure modes apart would be safe
        // and useless; `ah health` relies on it to name a repair.
        assert_ne!(
            Error::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .public_classification(),
            error.public_classification()
        );
        assert_eq!(
            Error::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .public_classification(),
            "permission denied"
        );
        assert_eq!(
            Error::Io(std::io::Error::from(std::io::ErrorKind::NotFound)).public_classification(),
            "not found"
        );
    }
}
