// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the LLM API proxy

/// Result type alias for operations that can fail
pub type Result<T> = std::result::Result<T, Error>;

/// Main error type for the LLM API proxy
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Configuration error: {message}")]
    Config { message: String },

    #[error("HTTP client error: {source}")]
    HttpClient {
        #[from]
        source: reqwest::Error,
    },

    #[error("API conversion error: {message}")]
    Conversion { message: String },

    #[error("Provider routing error: {message}")]
    Routing { message: String },

    #[error("Metrics collection error: {message}")]
    Metrics { message: String },

    #[error("Scenario playback error: {message}")]
    Scenario { message: String },

    /// The scenario FILE is wrong, as opposed to the request not matching it.
    ///
    /// Playback answers a request it cannot place with a minimal response,
    /// which is right for "this turn is not in the script" and wrong for "this
    /// script cannot be played": an unresolvable `${…}` placeholder is a typo,
    /// and degrading it to an empty answer hides the cause a long way from the
    /// symptom — a file written where the loop is not looking, with no
    /// explanation attached. This variant is never absorbed by that fallback.
    #[error("Scenario authoring error: {message}")]
    ScenarioAuthoring { message: String },

    /// A runtime placeholder (`${capture:…}`, `${var:…}`) whose value does
    /// not exist YET: the tool result it reads has not arrived, or the test
    /// has not written the variable (Scenario-Format.md "Runtime
    /// Placeholders"). Playback answers it with a retryable error and keeps
    /// the scenario cursor where it was, so the agent's retry gets the same
    /// turn once the value exists. Never absorbed by a fallback that would
    /// answer with something else instead.
    #[error("Scenario value pending: {message}")]
    ScenarioPending { message: String },

    #[error("Authentication error: {message}")]
    Authentication { message: String },

    #[error("Rate limit exceeded: {message}")]
    RateLimit { message: String },

    #[error("All credentials exhausted for provider {provider}: {message}")]
    CredentialsExhausted { provider: String, message: String },

    #[error("Credential error for {provider}: {status} - {message}")]
    CredentialError {
        provider: String,
        status: u16,
        message: String,
    },

    #[error("Spend ledger error: {message}")]
    SpendLedger { message: String },

    #[error("Serialization error: {source}")]
    Serialization {
        #[from]
        source: serde_json::Error,
    },

    #[error("YAML serialization error: {source}")]
    YamlSerialization {
        #[from]
        source: serde_yaml::Error,
    },

    #[error("IO error: {source}")]
    Io {
        #[from]
        source: std::io::Error,
    },

    #[error("Provider error: {provider} returned {status}: {message}")]
    Provider {
        provider: String,
        status: u16,
        message: String,
        /// Server-supplied Retry-After hint (parsed from the `Retry-After`
        /// header on 429/503/529 responses). `None` when the upstream did
        /// not include the header. Used by the retry loop to honor capacity
        /// throttles without surfacing the failure to the agent.
        retry_after: Option<std::time::Duration>,
        /// The response headers (lowercase names), from which the automated
        /// credential switcher reads rate/usage-limit reset timestamps
        /// (`RAR5`). Empty for errors that never reached a provider.
        headers: std::collections::HashMap<String, String>,
    },

    /// The automated credential switcher parked the session `Dormant` until
    /// its account's rate/usage limit resets (`RAR5`): the agent's request is
    /// answered with a 429 carrying `Retry-After`, and the daemon resumes the
    /// session on the same account at `reset_at_ms`.
    #[error(
        "Session parked: {provider} account {account} is rate limited until {reset_at_ms} \
         (Unix ms); the session resumes on the same account then"
    )]
    SessionParked {
        provider: String,
        account: String,
        reset_at_ms: u64,
        wait: std::time::Duration,
        status: u16,
        message: String,
    },

    #[error("Timeout error: {message}")]
    Timeout { message: String },

    /// Browser backend errors
    #[error("Browser backend error: {message}")]
    BrowserBackend { message: String },

    #[error("Unknown error: {message}")]
    Unknown { message: String },
}

// TODO: Uncomment when telemetry crate is integrated
// impl From<telemetry::Error> for Error {
//     fn from(err: telemetry::Error) -> Self {
//         Error::Metrics {
//             message: err.to_string(),
//         }
//     }
// }

// TODO: Uncomment when dynamic-router crate is integrated
// impl From<dynamic_router::Error> for Error {
//     fn from(err: dynamic_router::Error) -> Self {
//         Error::Routing {
//             message: err.to_string(),
//         }
//     }
// }

// TODO: Uncomment when weighted-balance crate is integrated
// impl From<weighted_balance::Error> for Error {
//     fn from(err: weighted_balance::Error) -> Self {
//         Error::Routing {
//             message: err.to_string(),
//         }
//     }
// }
