// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote LLM proxy: `llm-api-proxy` run as a long-lived service that the
//! agents of several devices route through
//! (`specs/Remote-LLM-Proxy.md`).
//!
//! - [`ca`]: the proxy's name-constrained CA — generation, fingerprinting,
//!   inspection and the check a device runs before trusting a fetched CA.
//!   Also holds a second, narrowly-scoped CA's generation and checks
//!   (decision Q113, `specs/Remote-LLM-Proxy-Trust.md` § Per-host CA
//!   selection).
//! - [`state`]: the CA state directory (`ca.pem`, `ca-key.pem`, `ca.json`),
//!   generated once and replaced by rotation.
//! - [`auth`]: device-token authentication ([`auth::DeviceTokenVerifier`]).
//! - [`auth_host`]: the proxy's own answers on the token endpoint hosts of
//!   held logins (placeholder refreshes, issuer discovery, refusals).
//! - [`capture`]: capture sessions — their bound account, policy and the
//!   per-session request logs.
//! - [`health`]: account health, when `401`s mark an account unhealthy
//!   (decision Q95).
//! - [`recheck`]: the re-check of an account its organization refuses, until
//!   its access returns (RLP-AREQ7).
//! - [`selection`]: proxy-side account selection, the limit book and the
//!   selection settings (`specs/Remote-LLM-Proxy-Account-Selection.md`).
//! - [`path_policy`]: the requests of an injected host that may carry the
//!   proxy's credential (the per-host allowlists, decision Q42).
//! - [`injection`]: upstream credential injection from the proxy host's own
//!   credential registry ([`injection::UpstreamCredentialSource`]).
//! - [`server`]: the TLS-first `serve-remote` listener.
//! - [`observability`]: the admin surface's status document and Prometheus
//!   exposition (`crate::admin` decides who may read them).
//! - [`relay`]: the device relay a remote-proxy launch starts its agent behind
//!   (`raw-tls-mitm-launch --remote-proxy`).
//! - [`shim_link`]: the credential shim's link from the device relay to the
//!   proxy's switch coordinator
//!   (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`).
//! - [`server_verifier`]: the Agent Harbor server link — token introspection
//!   ([`server_verifier::ServerIntrospectionVerifier`]) and the CA fingerprint
//!   registration push.
//! - [`custody`]: the proxy-store marker and the custody fields of the
//!   registration (the vault device and the rotating logins held here).

pub mod auth;
pub mod auth_host;
pub mod ca;
pub mod capture;
pub mod credential_pipe;
pub mod custody;
pub mod fd_limit;
pub mod health;
pub mod injection;
pub mod limit_outbox;
pub mod loss_metrics;
pub mod observability;
pub mod outbox_common;
pub mod path_policy;
pub(crate) mod recheck;
pub mod relay;
pub mod relay_dial;
pub mod relay_log;
pub mod request_metrics;
pub mod selection;
pub mod server;
pub mod server_verifier;
pub mod shim_link;
pub mod state;
pub mod switch_asks;
pub(crate) mod switch_coordinator;
#[cfg(all(test, unix))]
pub(crate) mod test_process;
pub mod token_answers;
pub mod traffic_report;
pub mod transient;
pub mod usage_feed;
pub mod usage_metrics;

pub use auth::{
    AuthenticatedDevice, DeviceIdentity, DeviceToken, DeviceTokenVerifier, StaticTokenVerifier,
    TokenRejection, TokenVerdict, VerifierError, VerifierStatus,
};
pub use capture::{
    AccountEventLine, Binding, CaptureSession, CaptureSessionError, CaptureSessionIssued,
    CaptureSessionLimits, CaptureSessionRecord, CaptureSessionRequest, CaptureSessions,
    WELL_KNOWN_CAPTURE_SESSIONS,
};
pub use custody::{CustodyTracker, RegistrationCustody, mark_store};
pub use health::AccountHealthMonitor;
pub use injection::{
    AccountSelection, CredentialAudience, HELD_CREDENTIAL_MISSING, InjectionError,
    ROTATING_CREDENTIAL_UNSUPPORTED, RegistryCredentialSource, SelectedCredential,
    SelectionRequest, UpstreamCredential, UpstreamCredentialSource,
};
pub use selection::{LimitBook, SelectionReason, SelectionSettings};
pub use server::{
    ListenerLimits, RemoteProxyConfig, RemoteProxyError, RemoteProxyServer, RouteOverride,
};
pub use server_verifier::{
    CaChangeSink, DEFAULT_TOKEN_CACHE_TTL, ManualClock, RegistrationPusher, ServerClient,
    ServerIntrospectionVerifier, ServiceToken, SystemClock, VerifierClock,
};
pub use state::{
    CaCustody, CaMetadata, CaStateDir, CredentialEvidence, KeyLocation, KeySource, KeySourceRecord,
    ProxyCa,
};
pub use usage_feed::{
    BacklogBounds, FeedClock, FeedDrops, PostAnswer, ProblemSummary, RetryPolicy, TokioClock,
    UsageFeedConfig, UsageForwarder, UsagePoster, UsageSink,
};
