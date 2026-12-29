// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **out-of-TCB BYOS credential broker** (TPWI **M18**).
//!
//! The milestone's thesis, in one sentence: *"the agent process cannot read the
//! credential" is true only if the OS enforces it.* Same-UID co-location lets a
//! prompt-injected agent `ptrace` the broker, read
//! `/proc/$PID/{environ,mem,maps}`, open its admin socket, or trigger a core
//! dump — and `llm-api-proxy raw-tls-mitm-launch … -- <child>` does exactly that
//! today. So this crate is not a refactor of an existing claim; it is the
//! enforcement the claim was missing.
//!
//! # The four properties, and where each lives
//!
//! | Deliverable | Module | Shape |
//! |---|---|---|
//! | credentials only inside the broker; auth injected at egress | [`egress`], [`vault`] | the credential has one reader, and it counts |
//! | separate UID/label; no `ptrace`, no `/proc`, no admin socket | [`isolation`] | a witness with no other constructor |
//! | the broker API is not a general proxy | [`destination`], [`redirect`] | a closed endpoint set + a validated-destination token |
//! | SaaS connector secrets are released only to their own hosts | [`destination`], [`relay`] | a per-connector exact-host policy, SNI and `Host` both checked, placeholders substituted in the broker (Department SaaS Connectors M2), only in the credential's own authenticating header |
//! | an upstream answer never hands a substituted secret back | [`echo`] | the secrets a request was given, in every form the response check searches |
//! | no debug endpoints; no crash dumps | [`admin`], [`isolation`] | a `cfg(test)`-only module in a featureless crate, and two `prctl`s |
//!
//! [`escape`] is the fifth: the enumerated **stages** at which a credential could
//! leave, which is what an open-domain red-team test must be driven from rather
//! than from a list of attacks somebody thought of.
//!
//! # What this crate deliberately does not do
//!
//! It does not open sockets, spawn the broker, or speak HTTP. Those belong to the
//! launcher (`ah-cli`) and to `llm-api-proxy`; a crate that did them could not be
//! unit-tested and — more to the point — its isolation properties would be
//! entangled with a runtime. What is here is the part that has to be *right*: the
//! decisions, the types that make a wrong order unrepresentable, and the syscalls
//! that read and write the kernel state the claim depends on.

#![forbid(unsafe_op_in_unsafe_fn)]
#![cfg(unix)]

pub mod admin;
pub mod destination;
pub mod echo;
pub mod egress;
pub mod escape;
pub mod isolation;
pub mod redirect;
pub mod relay;
pub mod uid_isolation;
pub mod vault;

pub use admin::{BrokerOperation, DEBUG_OPERATION_NAMES};
pub use destination::{
    AuthScheme, BrokeredMethod, BrokeredRequest, ConnectorAuthHeader, ConnectorDestination,
    ConnectorEgressPolicy, ConnectorPolicyError, ConnectorRefusal, DestinationRefusal,
    ObservedEgress, ProviderEndpoint, ValidatedDestination, validate_connector_destination,
    validate_destination,
};
pub use echo::{EchoEncoding, EchoFound, EchoGuard, EchoLocation};
pub use egress::{AuthorizedRequest, authorize, dispatch};
pub use escape::{DEFAULT_SENTINEL, EscapeMechanism, EscapeStage, contains_sentinel};
pub use isolation::{
    CredentialIsolationProfile, IsolatedBrokerWitness, IsolationRefusal, Pid, Uid,
};
pub use redirect::{MAX_REDIRECT_HOPS, RedirectHop, follow_redirects};
pub use relay::{
    BROKER_ADMIN_SOCKET_FILE, BROKER_ENDPOINT_FILE, BROKER_PID_FILE, BROKER_REF_PREFIX,
    BindingError, BrokerRef, ClientAuthStyle, ConnectorRelay, EgressRequest, OAuthTokenService,
    OAuthTokenSet, PersistError, PersistRequest, RELAY_HEADER_PREFIX, RELAY_OPERATION_HEADER,
    RELAY_TARGET_HOST_HEADER, RefreshRequest, RefreshedTokens, RelayRefusal, SubstitutedRequest,
    SubstitutionRefusal, TokenRefreshError, brokered_request_from_relay,
};
pub use vault::{BrokerCredential, CredentialVault, REDACTED};

/// The environment variable the isolation probe passes the sentinel in.
///
/// Named here rather than in the probe binary because the *test* and the probe must
/// agree on it, and two literals is how they end up disagreeing.
pub const PROBE_SENTINEL_ENV: &str = "AH_M18_PROBE_SENTINEL";

/// The environment variable naming the require-gate for the two-UID isolation walk.
///
/// Mirrors `AH_REQUIRE_GOSTI_FIXTURE=1` in this repo's `Justfile`: with it set, an
/// environment that cannot provide two real UIDs **fails** the gate instead of
/// recording a skip. A gate that silently skipped when its capability was missing
/// would be worse than one that is not run at all.
pub const REQUIRE_UID_ISOLATION_ENV: &str = "AH_REQUIRE_UID_ISOLATION_FIXTURE";
