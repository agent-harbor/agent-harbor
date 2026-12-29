// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **relay contract** between the proxy (in the agent's security context) and
//! the broker **process** (at its own uid).
//!
//! TPWI **M20** (M19 residual 1, which is M18 residual 1): the decisions in this
//! crate were all landed by M18 and its only production caller used them to
//! *refuse*, because `raw-tls-mitm-launch` ran the proxy and the agent in one
//! process tree under one uid. What was missing was the **working path**: a broker
//! at another uid that the proxy forwards provider requests through.
//!
//! # Why this module is here and not in the proxy
//!
//! Two processes have to agree on three header names and three handshake file
//! names, and this crate's own documentation already says why that agreement lives
//! in one place: *"two literals is how those two sites end up disagreeing"*
//! ([`crate::PROBE_SENTINEL_ENV`]). So the names and the mapping from a relayed
//! request onto a [`BrokeredRequest`] are here; the sockets, the TLS and the HTTP
//! stay in `llm-api-proxy`, which is the split the crate's module docs declare.
//!
//! # The mapping is what makes every M18 decision govern the relay
//!
//! [`brokered_request_from_relay`] does not validate anything. It *translates*,
//! and its output is a [`BrokeredRequest`] — the only input
//! [`validate_destination`](crate::destination::validate_destination) accepts. So
//! the provider allowlist, the segment-boundary path prefixes, the reserved
//! auth-header refusal, the host/path/header caps and the `https`-only rule all
//! apply to a relayed request for free, and a relay that wanted to bypass them
//! would have to construct a [`ValidatedDestination`](crate::destination::ValidatedDestination),
//! which it cannot.
//!
//! What this module *does* refuse is the small set of things that are facts about
//! the **relay envelope** rather than about the destination: a missing or
//! malformed target host, an operation name that is not
//! [`BrokerOperation::ForwardProviderRequest`], and a caller that tried to set a
//! relay header it does not own.

use std::fmt;

use crate::admin::BrokerOperation;
use crate::destination::BrokeredRequest;

/// The header naming the provider host the relayed request is **for**.
///
/// The target cannot be carried in the request URI, because the URI the proxy
/// sends is the *broker's* loopback URI — that is what lets the proxy keep using
/// one ordinary HTTP client and one ordinary response type at the
/// `upstream_request_builder` seam instead of growing a second transport.
pub const RELAY_TARGET_HOST_HEADER: &str = "ah-broker-target-host";

/// The header naming the [`BrokerOperation`] being requested.
///
/// Present even though only one operation can be relayed, because "the operation
/// is implied by the endpoint" is how an operation surface stops being closed: the
/// name is parsed by [`BrokerOperation::from_wire`], so every name outside the
/// closed set — including every debug name the crate has ever had a handler for —
/// fails to route rather than being refused by a handler that exists.
pub const RELAY_OPERATION_HEADER: &str = "ah-broker-operation";

/// The prefix the broker owns. A caller may set exactly the two headers above and
/// nothing else beginning with it.
///
/// Without this a caller could set `ah-broker-target-host` twice, or set some
/// future relay header this build does not know, and the broker would read the
/// first and forward the rest to the provider.
pub const RELAY_HEADER_PREFIX: &str = "ah-broker-";

/// The file the broker writes its own pid into, in its handshake directory.
///
/// The launcher reads the pid from here and then reads the **uid** from
/// `/proc/<pid>/status` — not from this file, and not from the spawn call. A uid a
/// launcher remembers asking for is a restatement of its own intent; a uid read
/// out of `/proc` is an observation of the running system.
pub const BROKER_PID_FILE: &str = "broker.pid";

/// The file the broker writes its loopback endpoint (`ip:port`) into.
pub const BROKER_ENDPOINT_FILE: &str = "broker.endpoint";

/// The broker's admin socket, inside a directory only the broker's uid may
/// traverse.
pub const BROKER_ADMIN_SOCKET_FILE: &str = "admin.sock";

/// Why a relayed request was refused **before** its destination was considered.
///
/// A closed set with stable ids, in the shape
/// [`DestinationRefusal`](crate::destination::DestinationRefusal) uses, because an
/// operator greps a refusal id and a test asserts one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelayRefusal {
    /// No [`RELAY_TARGET_HOST_HEADER`]. There is deliberately no default: a
    /// relayed request with no target is not a request for the provider the
    /// credential belongs to, and guessing one would mean guessing which
    /// credential to inject.
    MissingTargetHost,
    /// The operation name is not in the closed set.
    UnknownOperation {
        /// The name that was asked for.
        name: String,
    },
    /// A known operation that is not the one the relay carries.
    OperationIsNotForward {
        /// The operation that was asked for.
        operation: &'static str,
    },
    /// The caller set a header inside [`RELAY_HEADER_PREFIX`] that it does not
    /// own, or set one of the two it does own more than once.
    ReservedRelayHeader {
        /// The offending header name, lowercased.
        header: String,
    },
    /// The relayed request carried a query string.
    ///
    /// # Why this is refused rather than forwarded
    ///
    /// [`validate_destination`](crate::destination::validate_destination) judges a
    /// **path**: `path_is_allowlisted` compares at a segment boundary and
    /// `path_is_normalized` refuses percent-encoded separators. A query string is
    /// neither, so forwarding one would mean either validating a string whose
    /// grammar the allowlist does not model, or passing bytes to the provider that
    /// nothing in this crate looked at. The inference endpoints in
    /// [`ProviderEndpoint::ALL`](crate::destination::ProviderEndpoint::ALL) are
    /// addressed without one.
    ///
    /// This is the fail-closed direction and it is a **limitation**, not a
    /// security property: a provider route that needs a query parameter cannot be
    /// relayed by this build. See the M20 ledger entry's residual.
    QueryStringNotPermitted {
        /// The query that was supplied, for the diagnostic. A query string is
        /// caller-supplied and may be long, so it is truncated — a refusal is not
        /// a reason to copy an unbounded attacker string into an error value.
        query: String,
    },
}

impl RelayRefusal {
    /// Every refusal, in declaration order, as a value with a placeholder payload.
    ///
    /// Values rather than ids, unlike [`crate::IsolationRefusal::ALL_IDS`], because
    /// the sweep in `llm-api-proxy` renders each one: a refusal whose `Display` is
    /// wrong is as much a defect as one that never fires.
    pub fn all_shapes() -> Vec<Self> {
        vec![
            Self::MissingTargetHost,
            Self::UnknownOperation {
                name: "dump-credential".to_string(),
            },
            Self::OperationIsNotForward {
                operation: BrokerOperation::Health.id(),
            },
            Self::ReservedRelayHeader {
                header: RELAY_TARGET_HOST_HEADER.to_string(),
            },
            Self::QueryStringNotPermitted {
                query: "beta=true".to_string(),
            },
        ]
    }

    /// The cap on the query text echoed into [`Self::QueryStringNotPermitted`].
    pub const MAX_ECHOED_QUERY_LEN: usize = 64;

    /// The stable, greppable identifier. Exhaustive `match`: a variant added
    /// without an id does not compile.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::MissingTargetHost => "broker_relay_missing_target_host",
            Self::UnknownOperation { .. } => "broker_relay_unknown_operation",
            Self::OperationIsNotForward { .. } => "broker_relay_operation_is_not_forward",
            Self::ReservedRelayHeader { .. } => "broker_relay_reserved_header",
            Self::QueryStringNotPermitted { .. } => "broker_relay_query_string_not_permitted",
        }
    }
}

impl fmt::Display for RelayRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = self.id();
        match self {
            Self::MissingTargetHost => write!(
                f,
                "{id}: a relayed request carried no {RELAY_TARGET_HOST_HEADER}, so there is no \
                 destination to validate and no provider to inject a credential for"
            ),
            Self::UnknownOperation { name } => write!(
                f,
                "{id}: {name:?} is not one of the broker's operations, so it does not route to a \
                 handler"
            ),
            Self::OperationIsNotForward { operation } => write!(
                f,
                "{id}: {operation:?} is a broker operation but not the one the relay carries"
            ),
            Self::ReservedRelayHeader { header } => write!(
                f,
                "{id}: {header:?} is a header the broker owns; a caller may set only \
                 {RELAY_TARGET_HOST_HEADER} and {RELAY_OPERATION_HEADER}, each once"
            ),
            Self::QueryStringNotPermitted { query } => write!(
                f,
                "{id}: a relayed request may not carry a query string (got {query:?}); the \
                 destination validator judges a path, and a query string is not one"
            ),
        }
    }
}

impl std::error::Error for RelayRefusal {}

/// Translate a relayed request into the [`BrokeredRequest`]
/// [`validate_destination`](crate::destination::validate_destination) judges.
///
/// `method` and `path` are the relayed request's own method and path — the path is
/// the **provider's** path, which the proxy puts on the broker's URI unchanged so
/// the broker's allowlist decision is made about the same string the provider will
/// see. `headers` are the caller's headers with lowercased names.
///
/// # Why the scheme and port are fixed here rather than carried
///
/// A relayed request names a host and nothing else about the transport. Letting a
/// caller carry a scheme would make `http` representable, and `validate_destination`
/// refusing it would be the *second* line of defence rather than the only one
/// needed. A broker whose relay cannot express cleartext does not have to refuse
/// it: `scheme` is `https` and `port` is `None` by construction, and
/// [`DestinationRefusal::SchemeNotHttps`](crate::destination::DestinationRefusal::SchemeNotHttps)
/// stays reachable from the crate's own API for the non-relay caller.
///
/// The two relay headers are **removed** from the forwarded header list. Leaving
/// them in would send the broker's own envelope to the provider, and a provider's
/// access log is an egress channel like any other.
pub fn brokered_request_from_relay(
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: &[(String, String)],
) -> Result<BrokeredRequest, RelayRefusal> {
    // The query check comes FIRST, and its position is the point: everything below
    // it allocates per header, so a refusal placed after the sweep would do the
    // work it exists to avoid. It is also the cheapest and most structural of the
    // four, which is the order `validate_destination` itself is written in.
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        let mut echoed: String = query.chars().take(RelayRefusal::MAX_ECHOED_QUERY_LEN).collect();
        if query.chars().count() > RelayRefusal::MAX_ECHOED_QUERY_LEN {
            echoed.push('…');
        }
        return Err(RelayRefusal::QueryStringNotPermitted { query: echoed });
    }
    let mut target_host: Option<&str> = None;
    let mut operation: Option<&str> = None;
    let mut forwarded: Vec<(String, String)> = Vec::new();

    for (name, value) in headers {
        let lowered = name.to_ascii_lowercase();
        if !lowered.starts_with(RELAY_HEADER_PREFIX) {
            forwarded.push((lowered, value.clone()));
            continue;
        }
        // A relay header. Exactly two are the caller's to set, and each exactly
        // once — a second copy is the shape that lets a caller name one host for
        // the allowlist decision and another for the dial.
        let slot = match lowered.as_str() {
            RELAY_TARGET_HOST_HEADER => &mut target_host,
            RELAY_OPERATION_HEADER => &mut operation,
            _ => return Err(RelayRefusal::ReservedRelayHeader { header: lowered }),
        };
        if slot.is_some() {
            return Err(RelayRefusal::ReservedRelayHeader { header: lowered });
        }
        *slot = Some(value.as_str());
    }

    // The operation, parsed against the closed set. An absent operation header is
    // the forward operation: the relay has exactly one, and requiring a caller to
    // spell it would add a refusal with no security content. An operation header
    // that is PRESENT and names something else is refused.
    match operation {
        None => {}
        Some(name) => match BrokerOperation::from_wire(name) {
            None => {
                return Err(RelayRefusal::UnknownOperation {
                    name: name.to_string(),
                });
            }
            Some(BrokerOperation::ForwardProviderRequest) => {}
            Some(other) => {
                return Err(RelayRefusal::OperationIsNotForward {
                    operation: other.id(),
                });
            }
        },
    }

    let host = target_host.ok_or(RelayRefusal::MissingTargetHost)?;
    Ok(BrokeredRequest {
        method: method.to_string(),
        scheme: "https".to_string(),
        host: host.to_string(),
        port: None,
        userinfo: false,
        path: path.to_string(),
        headers: forwarded,
    })
}

// ===========================================================================
// SaaS connector credentials: placeholder substitution and token refresh
// (Department SaaS Connectors M2)
// ===========================================================================
//
// `specs/Department-SaaS-Connectors.md` § "Out-of-Process Refresh &
// Destination-Locked Injection": the agent sandbox receives a synthetic
// placeholder, `ah_broker_ref:<svc>:<cred>`, never the secret. This relay —
// which runs in the broker process, at the broker's uid — substitutes the real
// bearer/API token **only** on a request whose TLS SNI and HTTP `Host` both
// match the connector's `allowed_egress_hosts`, refreshing an expired OAuth2
// access token itself, and never hands the refresh token to anything.
//
// # The order is the whole design
//
//   1. find every placeholder (anywhere a sandbox could put one);
//   2. refuse a placeholder in a position that is not a header value;
//   3. refuse a placeholder naming no binding, or one in any header but the
//      one its binding authenticates with, or that header in another form or
//      sent twice (an API may reflect any header it receives back
//      to the client, so the secret goes into the authenticating header only);
//   4. validate the destination for **every** binding named;
//   5. only then refresh (a network call that carries the refresh token) and
//      read the secret, adding each secret read to the request's
//      [`EchoGuard`], which the broker runs over the upstream's answer.
//
// Steps 1-4 touch no secret; the lend and refresh counters are asserted zero on
// every refusal, so a relay that read the credential and then refused would not
// pass. The refresh in step 5 is why the destination check comes first: the
// refresh token is sent to the issuer, and a sandbox that could trigger a
// refresh by sending a placeholder anywhere would have a request-amplification
// and timing oracle on a credential it must not be able to touch.

use std::collections::HashMap;
use std::ops::Range;

use zeroize::Zeroizing;

use crate::destination::{
    ConnectorAuthHeader, ConnectorDestination, ConnectorEgressPolicy, ConnectorRefusal,
    MAX_HEADERS, ObservedEgress, is_valid_ref_component, url_authority,
    validate_connector_destination,
};
use crate::echo::EchoGuard;
use crate::vault::REDACTED;

/// The prefix of a broker placeholder. The only text the sandbox ever holds in
/// place of a connector secret.
pub const BROKER_REF_PREFIX: &str = ah_domain_types::egress_host::BROKER_REF_PREFIX;

/// The most placeholders one request may carry. Each distinct one can trigger a
/// refresh, and the request comes from the sandbox.
pub const MAX_PLACEHOLDERS_PER_REQUEST: usize = 16;

/// Refresh an access token this many seconds *before* it expires, so a request
/// is never sent with a token that expires in flight.
pub const REFRESH_SKEW_SECS: u64 = 60;

/// After a failed refresh, do not call the issuer again for this many seconds.
/// Without it every sandbox request would be one token-endpoint call, which
/// is both an amplification primitive and a good way to get an OAuth client
/// rate-limited or revoked.
pub const REFRESH_COOLDOWN_SECS: u64 = 5;

/// The lifetime assumed when the issuer's answer carries no `expires_in`. RFC
/// 6749 §5.1 makes the field RECOMMENDED, and assuming "never" would let an
/// expired token be used forever; one hour is the common issuer default.
pub const DEFAULT_EXPIRES_IN_SECS: u64 = 3600;

/// A parsed placeholder: which service, which credential of it.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct BrokerRef {
    service: String,
    credential: String,
}

impl BrokerRef {
    /// A reference, validating both components against
    /// [`is_valid_ref_component`].
    pub fn new(service: &str, credential: &str) -> Option<Self> {
        (is_valid_ref_component(service) && is_valid_ref_component(credential)).then(|| Self {
            service: service.to_string(),
            credential: credential.to_string(),
        })
    }

    /// The service (`quickbooks`, `stripe`).
    pub fn service(&self) -> &str {
        &self.service
    }

    /// The credential name (`qbo-oauth`, `stripe-restricted-key`).
    pub fn credential(&self) -> &str {
        &self.credential
    }

    /// The placeholder text: `ah_broker_ref:<svc>:<cred>`. Safe to put in the
    /// sandbox's environment, files and prompts; it names a binding and carries
    /// no secret.
    pub fn placeholder(&self) -> String {
        format!("{BROKER_REF_PREFIX}{}:{}", self.service, self.credential)
    }
}

impl std::fmt::Display for BrokerRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.service, self.credential)
    }
}

/// Every placeholder in `text`, as byte ranges.
///
/// Detection is case-insensitive and **conservative**: `AH_BROKER_REF:` is
/// recognised so that the relay can refuse it, but it is never substituted, so
/// a case variant cannot slip past the "placeholder on a non-allowlisted host"
/// refusal by not looking like one. A prefix not followed by a well-formed
/// `<svc>:<cred>` is [`SubstitutionRefusal::MalformedPlaceholder`], never
/// ignored.
pub fn find_broker_refs(text: &str) -> Result<Vec<(Range<usize>, BrokerRef)>, SubstitutionRefusal> {
    let lowered = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = lowered[from..].find(BROKER_REF_PREFIX) {
        let start = from + at;
        let after = start + BROKER_REF_PREFIX.len();
        if &text[start..after] != BROKER_REF_PREFIX {
            return Err(SubstitutionRefusal::MalformedPlaceholder);
        }
        let component_len = |s: &str| {
            s.bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count()
        };
        let svc_len = component_len(&text[after..]);
        let colon = after + svc_len;
        if svc_len == 0 || text.as_bytes().get(colon) != Some(&b':') {
            return Err(SubstitutionRefusal::MalformedPlaceholder);
        }
        let cred_start = colon + 1;
        let cred_len = component_len(&text[cred_start..]);
        let end = cred_start + cred_len;
        let reference = BrokerRef::new(&text[after..colon], &text[cred_start..end])
            .ok_or(SubstitutionRefusal::MalformedPlaceholder)?;
        found.push((start..end, reference));
        if found.len() > MAX_PLACEHOLDERS_PER_REQUEST {
            return Err(SubstitutionRefusal::TooManyPlaceholders);
        }
        from = end;
    }
    Ok(found)
}

/// Whether `bytes` contain the placeholder prefix in any ASCII case.
fn contains_ref_prefix(bytes: &[u8]) -> bool {
    let needle = BROKER_REF_PREFIX.as_bytes();
    bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Whether a header **name** carries the placeholder prefix, in any ASCII
/// case, with or without its trailing `:`.
///
/// A field name is a token, which cannot contain `:` (RFC 9110 §5.1), so an
/// HTTP/1.1 parser splits the line `ah_broker_ref:svc:cred` at its first
/// colon into the name `ah_broker_ref` and the value `svc:cred`. Matching the
/// full prefix would therefore never fire on a name a running broker parsed;
/// matching the name part alone refuses that split placeholder too.
fn contains_ref_name_marker(bytes: &[u8]) -> bool {
    let needle = BROKER_REF_PREFIX.trim_end_matches(':').as_bytes();
    bytes.windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Why the relay refused to substitute. No payload carries a secret.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubstitutionRefusal {
    /// The placeholder prefix with no well-formed `<svc>:<cred>` after it, or
    /// in a case the relay does not substitute.
    MalformedPlaceholder,
    /// More than [`MAX_PLACEHOLDERS_PER_REQUEST`], or more than [`MAX_HEADERS`]
    /// headers.
    TooManyPlaceholders,
    /// More than [`MAX_HEADERS`] headers.
    TooManyHeaders {
        /// How many there were.
        count: usize,
    },
    /// A placeholder somewhere other than a header value. Substituting into a
    /// URL would put the secret in every access log between here and the API;
    /// into a body, in whatever the API echoes back.
    PlaceholderOutsideHeaderValues {
        /// `target`, `header_name` or `body`.
        location: &'static str,
    },
    /// A placeholder in a header value other than the one header its
    /// credential authenticates with. Substituting there would put
    /// the secret in a header the API may echo back to the client.
    PlaceholderOutsideAuthHeader {
        /// The header the placeholder was in, lowercase (truncated).
        header: String,
        /// `<svc>:<cred>`.
        reference: String,
        /// The header its credential authenticates with.
        expected: String,
    },
    /// The authenticating header carries the placeholder in another form than
    /// its binding's (no scheme, another scheme, text beside it, two
    /// placeholders), or the header is sent more than once.
    AuthHeaderMalformed {
        /// The authenticating header.
        header: String,
        /// `<svc>:<cred>`.
        reference: String,
        /// `not_in_its_form` or `repeated`.
        reason: &'static str,
    },
    /// A well-formed placeholder with no binding. Not forwarded: it names a
    /// credential this session was never given.
    UnknownPlaceholder {
        /// `<svc>:<cred>` (not secret).
        reference: String,
    },
    /// The destination failed validation for this binding.
    Destination {
        /// `<svc>:<cred>`.
        reference: String,
        /// The destination refusal.
        refusal: ConnectorRefusal,
    },
    /// The access token is expired and there is no refresh token.
    TokenExpiredNoRefresh {
        /// `<svc>:<cred>`.
        reference: String,
    },
    /// The refresh failed, or was not attempted (cooldown).
    TokenRefreshFailed {
        /// `<svc>:<cred>`.
        reference: String,
        /// A static cause id: `transport`, `rejected`, `malformed`, `cooldown`.
        cause: &'static str,
    },
    /// The secret contains a byte that cannot be in a header value.
    SecretNotHeaderSafe {
        /// `<svc>:<cred>`.
        reference: String,
    },
}

impl SubstitutionRefusal {
    /// The stable, greppable identifier.
    pub const fn id(&self) -> &'static str {
        match self {
            Self::MalformedPlaceholder => "broker_ref_malformed_placeholder",
            Self::TooManyPlaceholders => "broker_ref_too_many_placeholders",
            Self::TooManyHeaders { .. } => "broker_ref_too_many_headers",
            Self::PlaceholderOutsideHeaderValues { .. } => "broker_ref_outside_header_values",
            Self::PlaceholderOutsideAuthHeader { .. } => "broker_ref_outside_auth_header",
            Self::AuthHeaderMalformed { .. } => "broker_ref_auth_header_malformed",
            Self::UnknownPlaceholder { .. } => "broker_ref_unknown_placeholder",
            Self::Destination { .. } => "broker_ref_destination_refused",
            Self::TokenExpiredNoRefresh { .. } => "broker_ref_token_expired_no_refresh",
            Self::TokenRefreshFailed { .. } => "broker_ref_token_refresh_failed",
            Self::SecretNotHeaderSafe { .. } => "broker_ref_secret_not_header_safe",
        }
    }
}

impl std::fmt::Display for SubstitutionRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let id = self.id();
        match self {
            Self::MalformedPlaceholder => {
                write!(
                    f,
                    "{id}: {BROKER_REF_PREFIX} is not followed by a valid <svc>:<cred>"
                )
            }
            Self::TooManyPlaceholders => {
                write!(
                    f,
                    "{id}: more than {MAX_PLACEHOLDERS_PER_REQUEST} placeholders"
                )
            }
            Self::TooManyHeaders { count } => {
                write!(f, "{id}: {count} headers exceeds the cap of {MAX_HEADERS}")
            }
            Self::PlaceholderOutsideHeaderValues { location } => {
                write!(
                    f,
                    "{id}: a placeholder in the request {location} is never substituted"
                )
            }
            Self::PlaceholderOutsideAuthHeader {
                header,
                reference,
                expected,
            } => {
                write!(
                    f,
                    "{id}: {reference} is substituted only in the {expected} header, not in \
                     {header}"
                )
            }
            Self::AuthHeaderMalformed {
                header,
                reference,
                reason,
            } => {
                write!(
                    f,
                    "{id}: the {header} header carrying {reference} is refused ({reason})"
                )
            }
            Self::UnknownPlaceholder { reference } => {
                write!(f, "{id}: no credential is bound to {reference}")
            }
            Self::Destination { reference, refusal } => {
                write!(f, "{id}: {reference} may not be sent here: {refusal}")
            }
            Self::TokenExpiredNoRefresh { reference } => {
                write!(
                    f,
                    "{id}: {reference} has expired and carries no refresh token"
                )
            }
            Self::TokenRefreshFailed { reference, cause } => {
                write!(f, "{id}: refreshing {reference} failed ({cause})")
            }
            Self::SecretNotHeaderSafe { reference } => {
                write!(
                    f,
                    "{id}: the secret of {reference} cannot be carried in a header"
                )
            }
        }
    }
}

impl std::error::Error for SubstitutionRefusal {}

/// Why a binding could not be registered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindingError {
    /// The credential name is not a valid placeholder component.
    InvalidCredentialName,
    /// A binding for this `<svc>:<cred>` exists.
    Duplicate,
    /// The secret (or both tokens) is empty.
    EmptySecret,
    /// The token endpoint is not an https URL on one of the policy's token
    /// hosts.
    TokenEndpointNotAllowed {
        /// Which rule it broke.
        reason: &'static str,
    },
}

impl std::fmt::Display for BindingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidCredentialName => f.write_str("broker_binding_invalid_credential_name"),
            Self::Duplicate => f.write_str("broker_binding_duplicate"),
            Self::EmptySecret => f.write_str("broker_binding_empty_secret"),
            Self::TokenEndpointNotAllowed { reason } => {
                write!(f, "broker_binding_token_endpoint_not_allowed: {reason}")
            }
        }
    }
}

impl std::error::Error for BindingError {}

/// Whether `token_url` is somewhere the refresh token may be sent.
///
/// `https`, no userinfo, default port, and a host in `token_hosts`. A debug
/// build also accepts plain `http` to a **loopback** address so tests can run
/// a local mock issuer; a release build never does (the same posture, and the
/// same reason, as `AH_CODEX_AUTH_ISSUER` in `ah-cli`: an environment that
/// could point a shipped broker at another issuer could harvest the refresh
/// token).
pub fn token_endpoint_is_allowed(
    token_url: &str,
    token_hosts: &[String],
) -> Result<(), &'static str> {
    if cfg!(debug_assertions) {
        if let Some(rest) = token_url.strip_prefix("http://") {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            let (host, port_ok) = match authority.rsplit_once(':') {
                Some((host, port)) if !host.ends_with(':') => (
                    host,
                    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
                ),
                _ => (authority, true),
            };
            if port_ok && matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
                return Ok(());
            }
        }
    }
    let authority = match url_authority(token_url) {
        Ok(Some(authority)) => authority,
        Ok(None) => return Err("not an absolute URL"),
        Err(_) => return Err("malformed URL, userinfo, or a scheme other than https"),
    };
    // `url_authority` accepts only the https scheme (it refuses any other), but
    // it also parses `//host` protocol-relative references; a token endpoint
    // must name its scheme.
    if !token_url.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://")) {
        return Err("not an https URL");
    }
    if authority.contains(':') {
        let (host, port) = authority.rsplit_once(':').unwrap_or((authority, ""));
        if port != "443" || host.contains(':') {
            return Err("names a port other than 443");
        }
    }
    let host = authority.split(':').next().unwrap_or("").to_ascii_lowercase();
    if token_hosts.contains(&host) {
        Ok(())
    } else {
        Err("host is not one of the connector's token hosts")
    }
}

/// An OAuth2 token set held by the broker.
///
/// Not `Clone`; `Debug` prints lengths and the expiry only; every secret
/// field is [`Zeroizing`]. There is **no accessor** for the refresh token
/// outside this module: it is read in exactly one place, [`ConnectorRelay`]'s
/// refresh, and handed to exactly one function, [`OAuthTokenService::refresh`].
pub struct OAuthTokenSet {
    access_token: Zeroizing<String>,
    refresh_token: Option<Zeroizing<String>>,
    expires_at: Option<u64>,
    client_id: String,
    client_secret: Option<Zeroizing<String>>,
    token_url: String,
    client_auth: ClientAuthStyle,
    last_refresh_failure: Option<u64>,
}

impl OAuthTokenSet {
    /// A token set.
    ///
    /// `access_token` may be empty when only a refresh token is known (the
    /// first request then refreshes). `expires_at` is Unix seconds.
    pub fn new(
        access_token: String,
        refresh_token: Option<String>,
        expires_at: Option<u64>,
        client_id: String,
        client_secret: Option<String>,
        token_url: String,
        client_auth: ClientAuthStyle,
    ) -> Self {
        Self {
            access_token: Zeroizing::new(access_token),
            refresh_token: refresh_token.filter(|t| !t.is_empty()).map(Zeroizing::new),
            expires_at,
            client_id,
            client_secret: client_secret.filter(|s| !s.is_empty()).map(Zeroizing::new),
            token_url,
            client_auth,
            last_refresh_failure: None,
        }
    }

    /// When the access token expires (Unix seconds), if known.
    pub fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    fn needs_refresh(&self, now: u64) -> bool {
        self.access_token.is_empty()
            || self.expires_at.is_some_and(|at| now.saturating_add(REFRESH_SKEW_SECS) >= at)
    }
}

impl std::fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field(
                "access_token",
                &format_args!("{REDACTED} ({} bytes)", self.access_token.len()),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| REDACTED),
            )
            .field("expires_at", &self.expires_at)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| REDACTED),
            )
            .field("token_url", &self.token_url)
            .finish()
    }
}

/// How the OAuth client authenticates at the token endpoint (RFC 6749 §2.3.1).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientAuthStyle {
    /// `client_id` and `client_secret` as form fields.
    Body,
    /// HTTP Basic with `client_id:client_secret`.
    Basic,
}

/// What the relay hands the token service to refresh with. Borrowed from the
/// relay's own memory for the duration of the call and not `Debug`.
pub struct RefreshRequest<'a> {
    /// The issuer's token endpoint, already checked against the policy.
    pub token_url: &'a str,
    /// The OAuth client id.
    pub client_id: &'a str,
    /// The OAuth client secret, for providers that need one.
    pub client_secret: Option<&'a str>,
    /// How the client authenticates.
    pub client_auth: ClientAuthStyle,
    /// The refresh token.
    pub refresh_token: &'a str,
}

/// The issuer's answer to a refresh.
pub struct RefreshedTokens {
    /// The new access token.
    pub access_token: Zeroizing<String>,
    /// A rotated refresh token, when the issuer issued one. The old one is
    /// then invalid at most issuers, so it must be persisted.
    pub refresh_token: Option<Zeroizing<String>>,
    /// The new token's lifetime in seconds (`expires_in`), when stated.
    pub expires_in_secs: Option<u64>,
}

/// Why a refresh did not produce a token. Static causes only: an issuer's
/// error body can echo the request, so no message from the wire is carried.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenRefreshError {
    /// The issuer could not be reached or answered something unreadable.
    Transport,
    /// The issuer refused the refresh token (`invalid_grant`, 400/401).
    Rejected,
    /// The answer was not a usable token response.
    Malformed,
}

impl TokenRefreshError {
    const fn cause(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Rejected => "rejected",
            Self::Malformed => "malformed",
        }
    }
}

/// The updated token set, for durable storage (sealing back into the vault).
pub struct PersistRequest<'a> {
    /// Which binding.
    pub reference: &'a BrokerRef,
    /// The access token now in force.
    pub access_token: &'a str,
    /// The refresh token now in force (rotated or unchanged).
    pub refresh_token: Option<&'a str>,
    /// When the access token expires, Unix seconds.
    pub expires_at: Option<u64>,
}

/// The token service could not store a refreshed token set.
///
/// A unit type on purpose: the cause (a locked vault, a full disk) is the
/// implementor's to log, and nothing the relay does depends on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PersistError;

impl std::fmt::Display for PersistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the refreshed token set could not be stored")
    }
}

impl std::error::Error for PersistError {}

/// The two effects a refresh needs from outside the crate: a network call to
/// the issuer, and durable storage of the result.
///
/// A trait, because this crate opens no sockets (see the crate docs) and
/// writes no vault. `ah-cli` implements it over HTTP and `ah-vault`; the
/// tests implement it over a loopback mock issuer.
pub trait OAuthTokenService {
    /// Exchange the refresh token for a new access token (RFC 6749 §6).
    fn refresh(&self, request: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError>;

    /// Durably store the new token set. A failure is reported, not fatal: the
    /// relay keeps the new tokens in memory (a rotated refresh token is the
    /// only live one, so dropping it would lose the grant).
    fn persist(&self, request: &PersistRequest<'_>) -> Result<(), PersistError>;
}

enum ConnectorSecret {
    Static(Zeroizing<String>),
    OAuth(OAuthTokenSet),
}

struct Binding {
    policy: ConnectorEgressPolicy,
    secret: ConnectorSecret,
}

/// An outbound request as the broker sees it.
pub struct EgressRequest<'a> {
    /// SNI, `Host`(s) and target authority the sandbox presented.
    pub observed: &'a ObservedEgress,
    /// The request target as received (`/v3/company/1/query?x=y`, or an
    /// absolute URL).
    pub target: &'a str,
    /// Headers in wire order.
    pub headers: &'a [(String, String)],
    /// The body, scanned for stray placeholders but never modified.
    pub body: &'a [u8],
}

/// A request with its placeholders resolved.
pub struct SubstitutedRequest {
    destination: Option<ConnectorDestination>,
    headers: Vec<(String, Zeroizing<String>, bool)>,
    refreshed: Vec<BrokerRef>,
    persist_failures: Vec<BrokerRef>,
    echo_guard: EchoGuard,
}

impl SubstitutedRequest {
    /// The headers to put on the wire, in order. Values may carry a secret:
    /// send them, never log them.
    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(n, v, _)| (n.as_str(), v.as_str()))
    }

    /// The names of the headers a secret was substituted into.
    pub fn injected_header_names(&self) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(_, _, injected)| *injected)
            .map(|(n, _, _)| n.as_str())
            .collect()
    }

    /// The validated destination; `None` when the request carried no
    /// placeholder and was passed through unchanged.
    pub fn destination(&self) -> Option<&ConnectorDestination> {
        self.destination.as_ref()
    }

    /// Bindings whose access token was refreshed to serve this request.
    pub fn refreshed(&self) -> &[BrokerRef] {
        &self.refreshed
    }

    /// Bindings whose refreshed tokens could not be stored. The relay still
    /// holds them; the operator must be told the vault copy is stale.
    pub fn persist_failures(&self) -> &[BrokerRef] {
        &self.persist_failures
    }

    /// The response check for this request's answer (§ Destination lock rule
    /// 6): every secret substituted into it, in every form [`EchoGuard`]
    /// searches. Empty when nothing was substituted.
    pub fn echo_guard(&self) -> &EchoGuard {
        &self.echo_guard
    }

    /// Take the response check out, so the caller can drop the request's
    /// headers (and the secret in them) as soon as they are on the wire and
    /// keep only the check until the answer arrives. Leaves an empty guard.
    pub fn take_echo_guard(&mut self) -> EchoGuard {
        std::mem::take(&mut self.echo_guard)
    }
}

impl std::fmt::Debug for SubstitutedRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(n, v, injected)| (n.as_str(), if *injected { REDACTED } else { v.as_str() }))
            .collect();
        f.debug_struct("SubstitutedRequest")
            .field("destination", &self.destination)
            .field("headers", &headers)
            .field("refreshed", &self.refreshed)
            .field("echo_guard", &self.echo_guard)
            .finish()
    }
}

/// Step 3's header binding for one placeholder (§ Destination lock
/// rule 3): every header carrying `reference` must be its credential's
/// authenticating header, in that header's form with exactly one placeholder,
/// and the authenticating header must appear once. Reads no secret.
fn check_auth_header(
    reference: &BrokerRef,
    auth: &ConnectorAuthHeader,
    headers: &[(String, String)],
    per_header: &[Vec<(Range<usize>, BrokerRef)>],
) -> Result<(), SubstitutionRefusal> {
    let expected = auth.header_name();
    for ((name, value), refs) in headers.iter().zip(per_header) {
        if !refs.iter().any(|(_, found)| found == reference) {
            continue;
        }
        if !name.eq_ignore_ascii_case(expected) {
            return Err(SubstitutionRefusal::PlaceholderOutsideAuthHeader {
                header: name.chars().take(64).collect::<String>().to_ascii_lowercase(),
                reference: reference.to_string(),
                expected: expected.to_string(),
            });
        }
        let well_formed = match refs.as_slice() {
            [(range, _)] => auth.is_form_of(value, range.clone()),
            _ => false,
        };
        if !well_formed {
            return Err(SubstitutionRefusal::AuthHeaderMalformed {
                header: expected.to_string(),
                reference: reference.to_string(),
                reason: "not_in_its_form",
            });
        }
    }
    // Twice is refused even when only one copy carries the placeholder: which
    // copy an upstream reads is its choice, not the broker's.
    if headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case(expected)).count() > 1 {
        return Err(SubstitutionRefusal::AuthHeaderMalformed {
            header: expected.to_string(),
            reference: reference.to_string(),
            reason: "repeated",
        });
    }
    Ok(())
}

/// The broker's SaaS connector credential store and substitution engine.
///
/// One per broker process. `&mut self` throughout: a refresh mutates the token
/// set, and a single owner is what serialises concurrent requests onto one
/// refresh instead of N (a rotated refresh token is single-use at most
/// issuers).
#[derive(Default)]
pub struct ConnectorRelay {
    bindings: HashMap<BrokerRef, Binding>,
    lends: usize,
    refreshes: usize,
}

impl std::fmt::Debug for ConnectorRelay {
    /// Names and counts only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<String> = self.bindings.keys().map(ToString::to_string).collect();
        names.sort();
        f.debug_struct("ConnectorRelay")
            .field("bindings", &names)
            .field("lends", &self.lends)
            .field("refreshes", &self.refreshes)
            .finish()
    }
}

impl ConnectorRelay {
    /// An empty relay.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times a secret has been read to serve a request. Zero on every
    /// refusal; the count is part of the type for the reason
    /// [`CredentialVault::lend_count`](crate::vault::CredentialVault::lend_count)
    /// is.
    pub fn lend_count(&self) -> usize {
        self.lends
    }

    /// How many token-endpoint calls have been made.
    pub fn refresh_count(&self) -> usize {
        self.refreshes
    }

    /// Every host some binding may release its credential to, deduplicated and
    /// sorted. An egress broker accepts a tunnel only to one of these: a host no
    /// bound connector allows gets neither a credential nor a route.
    pub fn allowed_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = self
            .bindings
            .values()
            .flat_map(|binding| binding.policy.hosts().iter().cloned())
            .collect();
        hosts.sort();
        hosts.dedup();
        hosts
    }

    /// The placeholder for a binding, if one exists. The only credential-shaped
    /// value that may be given to the sandbox.
    pub fn placeholder(&self, service: &str, credential: &str) -> Option<String> {
        let reference = BrokerRef::new(service, credential)?;
        self.bindings.contains_key(&reference).then(|| reference.placeholder())
    }

    /// Bind a static secret (API key, bearer token) to `policy`.
    pub fn register_static(
        &mut self,
        credential: &str,
        policy: ConnectorEgressPolicy,
        secret: String,
    ) -> Result<BrokerRef, BindingError> {
        if secret.is_empty() {
            return Err(BindingError::EmptySecret);
        }
        self.insert(
            credential,
            policy,
            ConnectorSecret::Static(Zeroizing::new(secret)),
        )
    }

    /// Bind an OAuth2 token set to `policy`. The token endpoint is checked
    /// against the policy's token hosts now, so a bundle naming a different
    /// issuer is refused at load, not at first refresh.
    pub fn register_oauth(
        &mut self,
        credential: &str,
        policy: ConnectorEgressPolicy,
        tokens: OAuthTokenSet,
    ) -> Result<BrokerRef, BindingError> {
        if tokens.access_token.is_empty() && tokens.refresh_token.is_none() {
            return Err(BindingError::EmptySecret);
        }
        token_endpoint_is_allowed(&tokens.token_url, policy.token_hosts())
            .map_err(|reason| BindingError::TokenEndpointNotAllowed { reason })?;
        self.insert(credential, policy, ConnectorSecret::OAuth(tokens))
    }

    fn insert(
        &mut self,
        credential: &str,
        policy: ConnectorEgressPolicy,
        secret: ConnectorSecret,
    ) -> Result<BrokerRef, BindingError> {
        let reference = BrokerRef::new(policy.service(), credential)
            .ok_or(BindingError::InvalidCredentialName)?;
        if self.bindings.contains_key(&reference) {
            return Err(BindingError::Duplicate);
        }
        self.bindings.insert(reference.clone(), Binding { policy, secret });
        Ok(reference)
    }

    /// Resolve the placeholders in `request`, or refuse it. See the section
    /// comment for the order, which is the design.
    pub fn substitute(
        &mut self,
        request: &EgressRequest<'_>,
        tokens: &dyn OAuthTokenService,
        now_unix: u64,
    ) -> Result<SubstitutedRequest, SubstitutionRefusal> {
        if request.headers.len() > MAX_HEADERS {
            return Err(SubstitutionRefusal::TooManyHeaders {
                count: request.headers.len(),
            });
        }

        // 1-2. Find placeholders; only header values may carry one.
        if contains_ref_prefix(request.target.as_bytes()) {
            return Err(SubstitutionRefusal::PlaceholderOutsideHeaderValues { location: "target" });
        }
        if contains_ref_prefix(request.body) {
            return Err(SubstitutionRefusal::PlaceholderOutsideHeaderValues { location: "body" });
        }
        let mut per_header: Vec<Vec<(Range<usize>, BrokerRef)>> =
            Vec::with_capacity(request.headers.len());
        let mut distinct: Vec<BrokerRef> = Vec::new();
        for (name, value) in request.headers {
            if contains_ref_name_marker(name.as_bytes()) {
                return Err(SubstitutionRefusal::PlaceholderOutsideHeaderValues {
                    location: "header_name",
                });
            }
            let refs = find_broker_refs(value)?;
            for (_, reference) in &refs {
                if !distinct.contains(reference) {
                    distinct.push(reference.clone());
                }
            }
            per_header.push(refs);
        }
        if distinct.len() > MAX_PLACEHOLDERS_PER_REQUEST {
            return Err(SubstitutionRefusal::TooManyPlaceholders);
        }

        // Nothing to substitute: not the relay's business.
        if distinct.is_empty() {
            return Ok(SubstitutedRequest {
                destination: None,
                headers: request
                    .headers
                    .iter()
                    .map(|(n, v)| (n.to_ascii_lowercase(), Zeroizing::new(v.clone()), false))
                    .collect(),
                refreshed: Vec::new(),
                persist_failures: Vec::new(),
                echo_guard: EchoGuard::new(),
            });
        }

        // 3. Every placeholder names a binding, and sits only in that
        // binding's authenticating header, in its form.
        for reference in &distinct {
            let binding = self.bindings.get(reference).ok_or_else(|| {
                SubstitutionRefusal::UnknownPlaceholder {
                    reference: reference.to_string(),
                }
            })?;
            check_auth_header(
                reference,
                binding.policy.auth_header(),
                request.headers,
                &per_header,
            )?;
        }

        // 4. The destination is releasable for every binding named. No secret
        // has been touched.
        let mut destination: Option<ConnectorDestination> = None;
        for reference in &distinct {
            let binding = self.bindings.get(reference).ok_or_else(|| {
                SubstitutionRefusal::UnknownPlaceholder {
                    reference: reference.to_string(),
                }
            })?;
            let validated = validate_connector_destination(&binding.policy, request.observed)
                .map_err(|refusal| SubstitutionRefusal::Destination {
                    reference: reference.to_string(),
                    refusal,
                })?;
            destination = Some(validated);
        }

        // 5. Refresh what has expired, then read the secrets.
        let mut refreshed = Vec::new();
        let mut persist_failures = Vec::new();
        for reference in &distinct {
            let outcome = self.ensure_fresh(reference, tokens, now_unix)?;
            if let Some(persisted) = outcome {
                refreshed.push(reference.clone());
                if !persisted {
                    persist_failures.push(reference.clone());
                }
            }
        }
        let mut headers = Vec::with_capacity(request.headers.len());
        let mut echo_guard = EchoGuard::new();
        for ((name, value), refs) in request.headers.iter().zip(&per_header) {
            if refs.is_empty() {
                headers.push((
                    name.to_ascii_lowercase(),
                    Zeroizing::new(value.clone()),
                    false,
                ));
                continue;
            }
            let mut out = Zeroizing::new(String::with_capacity(value.len() + 64));
            let mut cursor = 0;
            for (range, reference) in refs {
                out.push_str(&value[cursor..range.start]);
                let secret = self.lend(reference);
                if secret.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
                    return Err(SubstitutionRefusal::SecretNotHeaderSafe {
                        reference: reference.to_string(),
                    });
                }
                out.push_str(secret);
                echo_guard.add_secret(secret.as_bytes());
                cursor = range.end;
            }
            out.push_str(&value[cursor..]);
            headers.push((name.to_ascii_lowercase(), out, true));
        }
        Ok(SubstitutedRequest {
            destination,
            headers,
            refreshed,
            persist_failures,
            echo_guard,
        })
    }

    /// The secret to inject for `reference`, counting the read. Only reached
    /// after the destination was validated and the token freshened.
    fn lend(&mut self, reference: &BrokerRef) -> &str {
        self.lends += 1;
        match &self.bindings[reference].secret {
            ConnectorSecret::Static(secret) => secret.as_str(),
            ConnectorSecret::OAuth(tokens) => tokens.access_token.as_str(),
        }
    }

    /// Refresh `reference`'s OAuth token if it is due. `Some(persisted)` when a
    /// refresh happened.
    fn ensure_fresh(
        &mut self,
        reference: &BrokerRef,
        service: &dyn OAuthTokenService,
        now: u64,
    ) -> Result<Option<bool>, SubstitutionRefusal> {
        let name = reference.to_string();
        let Some(binding) = self.bindings.get_mut(reference) else {
            return Err(SubstitutionRefusal::UnknownPlaceholder { reference: name });
        };
        let ConnectorSecret::OAuth(tokens) = &mut binding.secret else {
            return Ok(None);
        };
        if !tokens.needs_refresh(now) {
            return Ok(None);
        }
        let Some(refresh_token) = tokens.refresh_token.as_ref() else {
            return Err(SubstitutionRefusal::TokenExpiredNoRefresh { reference: name });
        };
        if tokens
            .last_refresh_failure
            .is_some_and(|failed| now < failed.saturating_add(REFRESH_COOLDOWN_SECS))
        {
            return Err(SubstitutionRefusal::TokenRefreshFailed {
                reference: name,
                cause: "cooldown",
            });
        }
        self.refreshes += 1;
        let answer = service.refresh(&RefreshRequest {
            token_url: &tokens.token_url,
            client_id: &tokens.client_id,
            client_secret: tokens.client_secret.as_ref().map(|s| s.as_str()),
            client_auth: tokens.client_auth,
            refresh_token,
        });
        let answer = match answer {
            Ok(answer) if !answer.access_token.is_empty() => answer,
            Ok(_) => {
                tokens.last_refresh_failure = Some(now);
                return Err(SubstitutionRefusal::TokenRefreshFailed {
                    reference: name,
                    cause: TokenRefreshError::Malformed.cause(),
                });
            }
            Err(error) => {
                tokens.last_refresh_failure = Some(now);
                return Err(SubstitutionRefusal::TokenRefreshFailed {
                    reference: name,
                    cause: error.cause(),
                });
            }
        };
        tokens.last_refresh_failure = None;
        tokens.access_token = answer.access_token;
        if let Some(rotated) = answer.refresh_token.filter(|t| !t.is_empty()) {
            tokens.refresh_token = Some(rotated);
        }
        tokens.expires_at =
            Some(now.saturating_add(answer.expires_in_secs.unwrap_or(DEFAULT_EXPIRES_IN_SECS)));
        let persisted = service
            .persist(&PersistRequest {
                reference,
                access_token: &tokens.access_token,
                refresh_token: tokens.refresh_token.as_ref().map(|t| t.as_str()),
                expires_at: tokens.expires_at,
            })
            .is_ok();
        Ok(Some(persisted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destination::ProviderEndpoint;
    use crate::egress::dispatch;
    use crate::vault::CredentialVault;

    fn header(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    /// The launch materializes placeholders with `ah-domain-types`'
    /// `broker_placeholder` (it does not link this crate on every platform);
    /// the broker parses them here. Both must spell the same text.
    #[test]
    fn the_launch_and_the_broker_spell_a_placeholder_alike() {
        let reference = BrokerRef::new("stripe", "stripe-restricted-key").unwrap();
        assert_eq!(
            ah_domain_types::egress_host::broker_placeholder("stripe", "stripe-restricted-key")
                .as_deref(),
            Some(reference.placeholder().as_str())
        );
        let found = find_broker_refs(&reference.placeholder()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, reference);
        assert_eq!(
            ah_domain_types::egress_host::broker_placeholder("a:b", "c"),
            None
        );
    }

    /// The happy path, driven all the way through [`dispatch`]: a relayed request
    /// for an allowlisted endpoint validates, and the credential is lent **exactly
    /// once**.
    ///
    /// Driven through `dispatch` rather than stopping at the translation, because
    /// the claim this module makes is *"every M18 decision governs the relay"*, and
    /// a translation test alone would assert the translation.
    #[test]
    fn a_relayed_request_reaches_the_vault_exactly_once() {
        let endpoint = ProviderEndpoint::Anthropic;
        let request = brokered_request_from_relay(
            "POST",
            endpoint.path_prefixes()[0],
            None,
            &[
                header(RELAY_TARGET_HOST_HEADER, endpoint.host()),
                header(RELAY_OPERATION_HEADER, "forward"),
                header("Content-Type", "application/json"),
            ],
        )
        .expect("a well-formed relay envelope translates");
        // The relay headers do not travel onward.
        assert_eq!(
            request.headers,
            vec![header("content-type", "application/json")]
        );
        assert_eq!(request.scheme, "https");
        assert_eq!(request.port, None);
        assert!(!request.userinfo);

        let vault = CredentialVault::with_secret("the-secret-value");
        assert_eq!(vault.lend_count(), 0);
        let authorized = dispatch(&request, &vault, &[]).expect("an allowlisted relay dispatches");
        assert_eq!(
            vault.lend_count(),
            1,
            "an accepted relay reads the credential exactly once"
        );
        assert_eq!(
            authorized.auth_header_value(),
            Some("the-secret-value"),
            "the x-api-key scheme has no value prefix"
        );
        assert_eq!(authorized.url, "https://api.anthropic.com/v1/messages");
    }

    /// Every relay refusal is reachable by its own fixture, constructed so the
    /// earlier checks pass — a fixture failing two checks tests the earlier one and
    /// silently leaves the later one uncovered.
    #[test]
    fn every_relay_refusal_arm_is_reachable_by_its_own_fixture() {
        let host = ProviderEndpoint::Anthropic.host();
        let path = ProviderEndpoint::Anthropic.path_prefixes()[0];

        // The query refusal is FIRST in the function, so it gets its own fixture
        // rather than a table row: an envelope that carries a query reaches it
        // whatever else is wrong, and every row below carries no query — otherwise
        // this arm would shadow all four of them.
        assert_eq!(
            brokered_request_from_relay(
                "POST",
                path,
                Some("beta=true"),
                &[header(RELAY_TARGET_HOST_HEADER, host)]
            )
            .expect_err("a query string must be refused")
            .id(),
            "broker_relay_query_string_not_permitted"
        );
        // The control, one variable changed: an EMPTY query is not a query.
        brokered_request_from_relay(
            "POST",
            path,
            Some(""),
            &[header(RELAY_TARGET_HOST_HEADER, host)],
        )
        .expect("an empty query is indistinguishable from none");
        // And the echoed query is capped, so a refusal does not copy an unbounded
        // caller string into an error value (axis 4 applied to the diagnostic).
        //
        // THE LENGTH IS AN INDEPENDENT LITERAL, and it has to be. The first version
        // of this fixture wrote `"a".repeat(MAX_ECHOED_QUERY_LEN * 4)` — so census
        // row R09, which widens the bound from 64 to 65 535, widened the probe
        // input by the same factor and the echo was still truncated. The row
        // SURVIVED against a CAUGHT prediction for that reason alone. That is axis
        // 3's first shape ("a constant the test loops over itself") one level out:
        // a fixture derived from the bound it probes moves with the bound instead
        // of straddling it.
        //
        // The second assertion is the part that cannot go stale: it fails if anyone
        // raises the constant past the literal, which is the only way this fixture
        // could stop straddling the bound.
        let long_query = "a".repeat(256);
        // A COMPILE-TIME assertion, not a runtime one. `clippy -D warnings` flagged
        // the runtime form under `assertions_on_constants`, and the lint is right:
        // both sides are constants, so `const { assert!(..) }` is strictly stronger
        // — it moves the failure from "this test fails" to "this crate does not
        // build", which is the difference between a test that can be deleted and a
        // property that cannot. M19 recorded the same correction for the same lint.
        //
        // No message: `panic!` in a const block takes no format arguments. The
        // reason is here instead — this fixture's 256-character query must STRADDLE
        // `MAX_ECHOED_QUERY_LEN`, because a probe input derived from the bound it
        // probes moves with the bound and cannot detect it changing. That is what
        // made census row R09 survive a CAUGHT prediction.
        const { assert!(RelayRefusal::MAX_ECHOED_QUERY_LEN < 256) };
        let echoed = brokered_request_from_relay(
            "POST",
            path,
            Some(&long_query),
            &[header(RELAY_TARGET_HOST_HEADER, host)],
        )
        .expect_err("still refused")
        .to_string();
        assert!(
            !echoed.contains(&long_query),
            "the refusal must not echo the whole query"
        );
        assert!(
            echoed.contains('…'),
            "a truncated echo must say that it was truncated: {echoed}"
        );

        let cases: Vec<(&str, Vec<(String, String)>)> = vec![
            // No target host, everything else well formed.
            (
                "broker_relay_missing_target_host",
                vec![header(RELAY_OPERATION_HEADER, "forward")],
            ),
            // A target host IS present, so the missing-host arm passes and the
            // operation arm is the one that answers.
            (
                "broker_relay_unknown_operation",
                vec![
                    header(RELAY_TARGET_HOST_HEADER, host),
                    header(RELAY_OPERATION_HEADER, "dump-credential"),
                ],
            ),
            (
                "broker_relay_operation_is_not_forward",
                vec![
                    header(RELAY_TARGET_HOST_HEADER, host),
                    header(RELAY_OPERATION_HEADER, "health"),
                ],
            ),
            (
                "broker_relay_reserved_header",
                vec![
                    header(RELAY_TARGET_HOST_HEADER, host),
                    header("ah-broker-something-else", "x"),
                ],
            ),
        ];
        let reached: Vec<&str> = cases
            .iter()
            .map(|(_, headers)| {
                brokered_request_from_relay("POST", path, None, headers)
                    .expect_err("must refuse")
                    .id()
            })
            .collect();
        let expected: Vec<&str> = cases.iter().map(|(id, _)| *id).collect();
        assert_eq!(reached, expected, "each fixture must reach its OWN arm");

        // The whole closed set was reached. `all_shapes` is an independent
        // transcription, so emptying either list cannot empty the comparison.
        let mut reached_sorted = reached.clone();
        // The query arm was reached by its own fixture above, outside the table.
        reached_sorted.push("broker_relay_query_string_not_permitted");
        reached_sorted.sort_unstable();
        let mut all_sorted: Vec<&str> =
            RelayRefusal::all_shapes().iter().map(RelayRefusal::id).collect();
        all_sorted.sort_unstable();
        assert_eq!(reached_sorted, all_sorted);
    }

    /// A duplicated relay header is refused. This is the arm that stops a caller
    /// naming one host for the allowlist decision and another for the dial.
    #[test]
    fn a_duplicated_relay_header_is_refused() {
        let refusal = brokered_request_from_relay(
            "POST",
            "/v1/messages",
            None,
            &[
                header(RELAY_TARGET_HOST_HEADER, "api.anthropic.com"),
                header(RELAY_TARGET_HOST_HEADER, "evil.test"),
            ],
        )
        .expect_err("a duplicated target host must be refused");
        assert_eq!(refusal.id(), "broker_relay_reserved_header");
        // And the control, one variable changed: a single copy of the same header
        // is accepted. Without it the refusal above is consistent with a relay
        // that refuses the header outright.
        brokered_request_from_relay(
            "POST",
            "/v1/messages",
            None,
            &[header(RELAY_TARGET_HOST_HEADER, "api.anthropic.com")],
        )
        .expect("one copy of the target host is how the relay is addressed");
    }

    /// The relay cannot express cleartext, a non-default port or userinfo — so the
    /// three transport refusals in `validate_destination` are defence in depth over
    /// an invariant this function establishes, and the invariant is **asserted**
    /// here rather than left inferred (an unreachability premise that is unasserted
    /// is a guess).
    #[test]
    fn the_relay_envelope_cannot_express_a_non_https_transport() {
        for host in [
            "api.anthropic.com",
            "api.openai.com",
            // Including a host the allowlist refuses: the invariant is about the
            // envelope, not about the destination, so it must hold for every host.
            "evil.test",
            "http://api.anthropic.com",
        ] {
            let request = brokered_request_from_relay(
                "POST",
                "/v1/messages",
                None,
                &[header(RELAY_TARGET_HOST_HEADER, host)],
            )
            .expect("the envelope translates whatever the host is");
            assert_eq!(request.scheme, "https");
            assert_eq!(request.port, None);
            assert!(!request.userinfo);
        }
    }

    /// The caller may not pre-set the credential header, and the refusal comes from
    /// `validate_destination` rather than from the relay — asserted here so the
    /// division of labour between the two is a property of the code and not a
    /// comment.
    #[test]
    fn a_caller_supplied_auth_header_is_refused_by_the_destination_validator() {
        let request = brokered_request_from_relay(
            "POST",
            "/v1/messages",
            None,
            &[
                header(RELAY_TARGET_HOST_HEADER, "api.anthropic.com"),
                header("X-Api-Key", "an-attacker-supplied-key"),
            ],
        )
        .expect("the relay translates it; the validator refuses it");
        let vault = CredentialVault::with_secret("the-secret-value");
        let refusal = dispatch(&request, &vault, &[]).expect_err("must refuse");
        assert_eq!(refusal.id(), "broker_caller_supplied_auth_header");
        assert_eq!(
            vault.lend_count(),
            0,
            "a refused relay must not read the credential"
        );
    }

    /// The handshake file names are distinct and relative. A name with a path
    /// separator in it would let a broker write outside its own directory.
    #[test]
    fn the_handshake_file_names_are_distinct_relative_names() {
        let names = [
            BROKER_PID_FILE,
            BROKER_ENDPOINT_FILE,
            BROKER_ADMIN_SOCKET_FILE,
        ];
        let mut sorted = names.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            names.len(),
            "handshake names must be distinct"
        );
        for name in names {
            assert!(!name.contains('/'), "{name} must be a bare file name");
            assert!(!name.contains('\\'), "{name} must be a bare file name");
            assert!(!name.starts_with('.') || name == ".", "{name}");
        }
        // Both relay headers live under the prefix the broker owns, or the
        // reserved-header sweep above would not cover them.
        for name in [RELAY_TARGET_HOST_HEADER, RELAY_OPERATION_HEADER] {
            assert!(name.starts_with(RELAY_HEADER_PREFIX), "{name}");
            assert_eq!(name, name.to_ascii_lowercase(), "{name} must be lowercase");
        }
    }
}

#[cfg(test)]
mod connector_tests {
    //! Tests for [`ConnectorRelay`].
    //!
    //! # What is faked, and why
    //!
    //! [`RecordingIssuer`] stands in for the OAuth2 token endpoint and the
    //! vault's write-back, because this crate opens no sockets and writes no
    //! vault by design (see the crate docs); the [`OAuthTokenService`] trait is
    //! the seam where those effects enter. The stand-in *records* every call so
    //! the tests can assert what the issuer was sent and, as importantly, that
    //! it was **not** called on a refusal. The wire behaviour (a real form
    //! POST to a real local HTTP listener, and the vault seal-back) is covered
    //! without any fake in `ah-cli`'s
    //! `test_service_credential_oauth_bundle_seals_and_refreshes_in_broker`.
    //! Every secret in these tests is a labelled dummy.

    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::destination::{ConnectorEgressPolicy, ObservedEgress};

    const ACCESS_OLD: &str = "ACCESS-TOKEN-OLD-DUMMY";
    const ACCESS_NEW: &str = "ACCESS-TOKEN-NEW-DUMMY";
    const REFRESH_OLD: &str = "REFRESH-TOKEN-OLD-DUMMY";
    const REFRESH_NEW: &str = "REFRESH-TOKEN-ROTATED-DUMMY";
    const CLIENT_SECRET: &str = "CLIENT-SECRET-DUMMY";
    const NOW: u64 = 1_000_000;

    /// (token_url, client_id, client_secret, refresh_token) of one refresh call.
    type RefreshCall = (String, String, Option<String>, String);
    /// (access_token, refresh_token, expires_in) the issuer answers with.
    type Answer = Result<(String, Option<String>, Option<u64>), TokenRefreshError>;
    /// (access_token, refresh_token, expires_at) handed to storage.
    type Stored = (String, Option<String>, Option<u64>);
    /// (location, target, headers, body) of a placeholder-misplacement attempt.
    type Attempt<'a> = (&'a str, &'a str, Vec<(String, String)>, &'a [u8]);

    #[derive(Default)]
    struct RecordingIssuer {
        calls: RefCell<Vec<RefreshCall>>,
        answers: RefCell<Vec<Answer>>,
        persisted: RefCell<Vec<Stored>>,
        persist_fails: Cell<bool>,
    }

    impl RecordingIssuer {
        fn answering(answer: Result<(&str, Option<&str>, Option<u64>), TokenRefreshError>) -> Self {
            let issuer = Self::default();
            issuer.push(answer);
            issuer
        }
        fn push(&self, answer: Result<(&str, Option<&str>, Option<u64>), TokenRefreshError>) {
            self.answers
                .borrow_mut()
                .push(answer.map(|(a, r, e)| (a.to_string(), r.map(ToString::to_string), e)));
        }
    }

    impl OAuthTokenService for RecordingIssuer {
        fn refresh(&self, r: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError> {
            self.calls.borrow_mut().push((
                r.token_url.to_string(),
                r.client_id.to_string(),
                r.client_secret.map(ToString::to_string),
                r.refresh_token.to_string(),
            ));
            let next = self.answers.borrow_mut().remove(0);
            next.map(|(access, refresh, expires)| RefreshedTokens {
                access_token: Zeroizing::new(access),
                refresh_token: refresh.map(Zeroizing::new),
                expires_in_secs: expires,
            })
        }
        fn persist(&self, r: &PersistRequest<'_>) -> Result<(), PersistError> {
            self.persisted.borrow_mut().push((
                r.access_token.to_string(),
                r.refresh_token.map(ToString::to_string),
                r.expires_at,
            ));
            if self.persist_fails.get() {
                Err(PersistError)
            } else {
                Ok(())
            }
        }
    }

    fn hosts(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    fn quickbooks_policy() -> ConnectorEgressPolicy {
        ConnectorEgressPolicy::new(
            "quickbooks",
            &hosts(&["quickbooks.api.intuit.com"]),
            &hosts(&["oauth.platform.intuit.com"]),
        )
        .unwrap()
    }

    fn tokens(access: &str, refresh: Option<&str>, expires_at: Option<u64>) -> OAuthTokenSet {
        OAuthTokenSet::new(
            access.to_string(),
            refresh.map(ToString::to_string),
            expires_at,
            "client-id-dummy".to_string(),
            Some(CLIENT_SECRET.to_string()),
            "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer".to_string(),
            ClientAuthStyle::Basic,
        )
    }

    fn qbo_relay(set: OAuthTokenSet) -> (ConnectorRelay, String) {
        let mut relay = ConnectorRelay::new();
        let reference = relay.register_oauth("qbo-oauth", quickbooks_policy(), set).unwrap();
        (relay, reference.placeholder())
    }

    fn auth_header(placeholder: &str) -> Vec<(String, String)> {
        vec![
            ("Accept".to_string(), "application/json".to_string()),
            ("Authorization".to_string(), format!("Bearer {placeholder}")),
        ]
    }

    fn call(
        relay: &mut ConnectorRelay,
        issuer: &RecordingIssuer,
        host: &str,
        headers: &[(String, String)],
        now: u64,
    ) -> Result<SubstitutedRequest, SubstitutionRefusal> {
        let observed = ObservedEgress::to(host);
        relay.substitute(
            &EgressRequest {
                observed: &observed,
                target: "/v3/company/1/query",
                headers,
                body: b"{}",
            },
            issuer,
            now,
        )
    }

    const QBO: &str = "quickbooks.api.intuit.com";

    #[test]
    fn an_expired_access_token_is_refreshed_out_of_process_and_the_grant_rotation_is_stored() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW - 10)));
        let issuer = RecordingIssuer::answering(Ok((ACCESS_NEW, Some(REFRESH_NEW), Some(3600))));
        let headers = auth_header(&placeholder);

        let served = call(&mut relay, &issuer, QBO, &headers, NOW).expect("served after refresh");
        let wire: Vec<(&str, &str)> = served.headers().collect();
        assert_eq!(
            wire,
            vec![
                ("accept", "application/json"),
                ("authorization", &format!("Bearer {ACCESS_NEW}")[..])
            ]
        );
        assert_eq!(served.injected_header_names(), vec!["authorization"]);
        assert_eq!(served.refreshed().len(), 1);
        assert!(served.persist_failures().is_empty());

        // The issuer was sent exactly the refresh grant, once.
        assert_eq!(relay.refresh_count(), 1);
        assert_eq!(
            issuer.calls.borrow().as_slice(),
            [(
                "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer".to_string(),
                "client-id-dummy".to_string(),
                Some(CLIENT_SECRET.to_string()),
                REFRESH_OLD.to_string()
            )]
        );
        // The rotated refresh token and the new expiry were handed to storage.
        assert_eq!(
            issuer.persisted.borrow().as_slice(),
            [(
                ACCESS_NEW.to_string(),
                Some(REFRESH_NEW.to_string()),
                Some(NOW + 3600)
            )]
        );

        // The next request reuses the fresh token: no second refresh.
        call(&mut relay, &issuer, QBO, &headers, NOW + 60).expect("served");
        assert_eq!(relay.refresh_count(), 1);
        assert_eq!(relay.lend_count(), 2);
        // And once the new token expires, the ROTATED refresh token is the one sent.
        issuer.push(Ok(("ACCESS-THIRD-DUMMY", None, Some(60))));
        call(&mut relay, &issuer, QBO, &headers, NOW + 3600).expect("served after second refresh");
        assert_eq!(issuer.calls.borrow()[1].3, REFRESH_NEW);
    }

    #[test]
    fn the_refresh_token_is_never_in_anything_the_sandbox_or_a_log_can_see() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW - 10)));
        let issuer = RecordingIssuer::answering(Ok((ACCESS_NEW, Some(REFRESH_NEW), Some(3600))));
        // What the sandbox is given:
        assert_eq!(placeholder, "ah_broker_ref:quickbooks:qbo-oauth");
        assert_eq!(
            relay.placeholder("quickbooks", "qbo-oauth").as_deref(),
            Some(placeholder.as_str())
        );
        assert_eq!(relay.placeholder("quickbooks", "other"), None);

        let served = call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).unwrap();
        // Every rendering the relay offers: Debug of relay, request and token set.
        let renderings = [
            format!("{relay:?}"),
            format!("{served:?}"),
            format!("{:?}", tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(1))),
            format!(
                "{}",
                SubstitutionRefusal::TokenRefreshFailed {
                    reference: "a:b".into(),
                    cause: "rejected"
                }
            ),
        ];
        for rendered in &renderings {
            for secret in [
                ACCESS_OLD,
                ACCESS_NEW,
                REFRESH_OLD,
                REFRESH_NEW,
                CLIENT_SECRET,
            ] {
                assert!(
                    !rendered.contains(secret),
                    "{secret} leaked into {rendered}"
                );
            }
        }
        // The substituted request carries the ACCESS token only.
        let all_values: String = served.headers().map(|(_, v)| v).collect::<Vec<_>>().join("|");
        assert!(all_values.contains(ACCESS_NEW));
        assert!(!all_values.contains(REFRESH_OLD) && !all_values.contains(REFRESH_NEW));
    }

    #[test]
    fn a_refused_destination_never_reaches_the_issuer_or_the_secret() {
        // An EXPIRED token: the sandbox's best chance to trigger a refresh by
        // sending the placeholder somewhere it should not.
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW - 10)));
        let issuer = RecordingIssuer::default();
        let headers = auth_header(&placeholder);
        for host in [
            "evil.example.com",
            "oauth.platform.intuit.com",
            "api.hubapi.com",
        ] {
            match call(&mut relay, &issuer, host, &headers, NOW) {
                Err(SubstitutionRefusal::Destination { refusal, .. }) => {
                    assert_eq!(refusal.id(), "connector_host_not_allowlisted", "{host}");
                }
                other => panic!("{host}: expected a destination refusal, got {other:?}"),
            }
        }
        // SNI/Host mismatch on the right host is refused too.
        let mismatch = ObservedEgress {
            sni: Some("evil.example.com".into()),
            host_headers: vec![QBO.into()],
            target_authority: None,
        };
        let refused = relay.substitute(
            &EgressRequest {
                observed: &mismatch,
                target: "/",
                headers: &headers,
                body: b"",
            },
            &issuer,
            NOW,
        );
        assert_eq!(refused.unwrap_err().id(), "broker_ref_destination_refused");
        assert_eq!((relay.refresh_count(), relay.lend_count()), (0, 0));
        assert!(
            issuer.calls.borrow().is_empty(),
            "the issuer must not be called"
        );
    }

    #[test]
    fn a_failed_refresh_is_refused_with_a_cooldown_and_keeps_the_old_grant() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW - 10)));
        let issuer = RecordingIssuer::answering(Err(TokenRefreshError::Rejected));
        let headers = auth_header(&placeholder);

        let refused = call(&mut relay, &issuer, QBO, &headers, NOW).unwrap_err();
        assert_eq!(
            refused,
            SubstitutionRefusal::TokenRefreshFailed {
                reference: "quickbooks:qbo-oauth".into(),
                cause: "rejected"
            }
        );
        assert_eq!(
            relay.lend_count(),
            0,
            "a failed refresh must not release the stale token"
        );
        // Inside the cooldown the issuer is not called again.
        let again = call(
            &mut relay,
            &issuer,
            QBO,
            &headers,
            NOW + REFRESH_COOLDOWN_SECS - 1,
        )
        .unwrap_err();
        assert!(matches!(
            again,
            SubstitutionRefusal::TokenRefreshFailed {
                cause: "cooldown",
                ..
            }
        ));
        assert_eq!(issuer.calls.borrow().len(), 1);
        // At the cooldown boundary it is retried, with the ORIGINAL refresh token.
        issuer.push(Ok((ACCESS_NEW, None, Some(3600))));
        call(
            &mut relay,
            &issuer,
            QBO,
            &headers,
            NOW + REFRESH_COOLDOWN_SECS,
        )
        .expect("retried");
        assert_eq!(issuer.calls.borrow().len(), 2);
        assert_eq!(issuer.calls.borrow()[1].3, REFRESH_OLD);
        // An answer with an empty access token is a malformed refresh, not a token.
        let (mut relay, placeholder) = qbo_relay(tokens("", Some(REFRESH_OLD), None));
        let issuer = RecordingIssuer::answering(Ok(("", None, None)));
        let refused = call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).unwrap_err();
        assert!(matches!(
            refused,
            SubstitutionRefusal::TokenRefreshFailed {
                cause: "malformed",
                ..
            }
        ));
    }

    #[test]
    fn an_expired_token_with_no_refresh_token_is_refused() {
        let (mut relay, placeholder) = qbo_relay(tokens(ACCESS_OLD, None, Some(NOW - 10)));
        let issuer = RecordingIssuer::default();
        let refused = call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).unwrap_err();
        assert_eq!(refused.id(), "broker_ref_token_expired_no_refresh");
        assert_eq!((relay.refresh_count(), relay.lend_count()), (0, 0));
        // A token with no expiry known is used as is.
        let (mut relay, placeholder) = qbo_relay(tokens(ACCESS_OLD, None, None));
        call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).expect("no expiry: served");
    }

    #[test]
    fn the_refresh_skew_boundary_is_exact() {
        // expires_at - now == SKEW refreshes; SKEW + 1 does not.
        for (expires_at, refreshes) in [
            (NOW + REFRESH_SKEW_SECS, 1),
            (NOW + REFRESH_SKEW_SECS + 1, 0),
        ] {
            let (mut relay, placeholder) =
                qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(expires_at)));
            let issuer = RecordingIssuer::answering(Ok((ACCESS_NEW, None, Some(3600))));
            call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).unwrap();
            assert_eq!(
                relay.refresh_count(),
                refreshes,
                "expires_at = now + {}",
                expires_at - NOW
            );
        }
        // Only a refresh token (no access token yet): the first request refreshes.
        let (mut relay, placeholder) = qbo_relay(tokens("", Some(REFRESH_OLD), None));
        let issuer = RecordingIssuer::answering(Ok((ACCESS_NEW, None, None)));
        call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).unwrap();
        assert_eq!(relay.refresh_count(), 1);
        // No `expires_in` in the answer assumes the documented default lifetime.
        assert_eq!(
            issuer.persisted.borrow()[0].2,
            Some(NOW + DEFAULT_EXPIRES_IN_SECS)
        );
    }

    #[test]
    fn a_storage_failure_is_reported_but_the_rotated_grant_is_kept_in_memory() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW - 10)));
        let issuer = RecordingIssuer::answering(Ok((ACCESS_NEW, Some(REFRESH_NEW), Some(10_000))));
        issuer.persist_fails.set(true);
        let served =
            call(&mut relay, &issuer, QBO, &auth_header(&placeholder), NOW).expect("served");
        assert_eq!(served.persist_failures().len(), 1);
        // Later refreshes use the rotated token even though it was never stored.
        issuer.push(Ok(("A3", None, Some(10))));
        call(
            &mut relay,
            &issuer,
            QBO,
            &auth_header(&placeholder),
            NOW + 20_000,
        )
        .unwrap();
        assert_eq!(issuer.calls.borrow()[1].3, REFRESH_NEW);
    }

    #[test]
    fn the_token_endpoint_must_be_https_on_a_token_host() {
        let hosts = hosts(&["oauth.platform.intuit.com"]);
        for ok in [
            "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer",
            "HTTPS://OAUTH.PLATFORM.INTUIT.COM/x",
            "https://oauth.platform.intuit.com:443/x",
            // A debug (test) build accepts a loopback http issuer; a release build does not.
            "http://127.0.0.1:8080/token",
            "http://localhost:9/token",
        ] {
            let expected = !ok.starts_with("http://") || cfg!(debug_assertions);
            assert_eq!(
                token_endpoint_is_allowed(ok, &hosts).is_ok(),
                expected,
                "{ok}"
            );
        }
        for bad in [
            "https://evil.example/token",
            "https://oauth.platform.intuit.com.evil.example/token",
            "https://oauth.platform.intuit.com@evil.example/token",
            "https://evil.example@oauth.platform.intuit.com/token",
            "https://oauth.platform.intuit.com:8443/token",
            "https://oauth.platform.intuit.com\\@evil.example/token",
            "http://oauth.platform.intuit.com/token",
            "http://127.0.0.1@evil.example/token",
            "http://127.0.0.1:80@evil.example/token",
            "http://127.0.0.1.evil.example/token",
            "//oauth.platform.intuit.com/token",
            "/token",
            "ftp://oauth.platform.intuit.com/token",
            "",
        ] {
            assert!(
                token_endpoint_is_allowed(bad, &hosts).is_err(),
                "{bad:?} must be refused"
            );
        }
        // Registration enforces it, so a hostile bundle fails at load.
        let mut relay = ConnectorRelay::new();
        let hostile = OAuthTokenSet::new(
            ACCESS_OLD.into(),
            Some(REFRESH_OLD.into()),
            None,
            "c".into(),
            None,
            "https://evil.example/token".into(),
            ClientAuthStyle::Body,
        );
        assert!(matches!(
            relay.register_oauth("qbo-oauth", quickbooks_policy(), hostile),
            Err(BindingError::TokenEndpointNotAllowed { .. })
        ));
        // A policy with no token host cannot hold an OAuth binding at all.
        let no_token_host = ConnectorEgressPolicy::new(
            "quickbooks",
            &["quickbooks.api.intuit.com".to_string()],
            &[],
        )
        .unwrap();
        assert!(
            relay
                .register_oauth(
                    "qbo-oauth",
                    no_token_host,
                    tokens(ACCESS_OLD, Some(REFRESH_OLD), None)
                )
                .is_err()
        );
    }

    #[test]
    fn registration_rejects_empty_duplicate_and_ill_named_bindings() {
        let mut relay = ConnectorRelay::new();
        assert_eq!(
            relay.register_static("k", quickbooks_policy(), String::new()).unwrap_err(),
            BindingError::EmptySecret
        );
        assert_eq!(
            relay.register_static("bad name", quickbooks_policy(), "s".into()).unwrap_err(),
            BindingError::InvalidCredentialName
        );
        relay.register_static("k", quickbooks_policy(), "s".into()).unwrap();
        assert_eq!(
            relay.register_static("k", quickbooks_policy(), "s".into()).unwrap_err(),
            BindingError::Duplicate
        );
        assert_eq!(
            relay
                .register_oauth("o", quickbooks_policy(), tokens("", None, None))
                .unwrap_err(),
            BindingError::EmptySecret
        );
    }

    #[test]
    fn placeholders_are_found_exactly_and_malformed_ones_are_refused() {
        let found =
            find_broker_refs("Bearer ah_broker_ref:stripe:rk-1, x ah_broker_ref:a_b:c-d.").unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].1, BrokerRef::new("stripe", "rk-1").unwrap());
        assert_eq!(
            &"Bearer ah_broker_ref:stripe:rk-1, x ah_broker_ref:a_b:c-d."[found[0].0.clone()],
            "ah_broker_ref:stripe:rk-1"
        );
        // The trailing period is not part of the credential name.
        assert_eq!(found[1].1.credential(), "c-d");
        assert!(find_broker_refs("no placeholder here").unwrap().is_empty());
        let too_long = format!("ah_broker_ref:{}:c", "s".repeat(65));
        for bad in [
            "ah_broker_ref:",
            "ah_broker_ref:svc",
            "ah_broker_ref:svc:",
            "ah_broker_ref::cred",
            "ah_broker_ref:svc cred",
            "AH_BROKER_REF:svc:cred",
            "Ah_Broker_Ref:svc:cred",
            too_long.as_str(),
        ] {
            assert_eq!(
                find_broker_refs(bad).unwrap_err(),
                SubstitutionRefusal::MalformedPlaceholder,
                "{bad:?}"
            );
        }
        // The cap on placeholders per value.
        let many = "ah_broker_ref:s:c ".repeat(MAX_PLACEHOLDERS_PER_REQUEST + 1);
        assert_eq!(
            find_broker_refs(&many).unwrap_err(),
            SubstitutionRefusal::TooManyPlaceholders
        );
    }

    #[test]
    fn a_placeholder_is_substituted_in_header_values_and_nowhere_else() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW + 9999)));
        let issuer = RecordingIssuer::default();
        let observed = ObservedEgress::to(QBO);
        let good = auth_header(&placeholder);
        let attempts: Vec<Attempt<'_>> = vec![
            (
                "target",
                "/q?token=ah_broker_ref:quickbooks:qbo-oauth",
                good.clone(),
                b"",
            ),
            (
                "target",
                "https://quickbooks.api.intuit.com/AH_BROKER_REF:quickbooks:qbo-oauth",
                good.clone(),
                b"",
            ),
            (
                "body",
                "/q",
                good.clone(),
                b"{\"k\":\"ah_broker_ref:quickbooks:qbo-oauth\"}",
            ),
            ("body", "/q", good.clone(), b"AH_Broker_Ref:x"),
            (
                "header_name",
                "/q",
                vec![(
                    "x-ah_broker_ref:quickbooks:qbo-oauth".to_string(),
                    "v".to_string(),
                )],
                b"",
            ),
            // The same placeholder as an HTTP/1.1 parser splits it: the field
            // name ends at the first `:`, so the name carries the prefix
            // without its colon and the value carries `<svc>:<cred>`.
            (
                "header_name",
                "/q",
                vec![(
                    "AH_Broker_Ref".to_string(),
                    "quickbooks:qbo-oauth".to_string(),
                )],
                b"",
            ),
        ];
        for (location, target, headers, body) in &attempts {
            let refused = relay
                .substitute(
                    &EgressRequest {
                        observed: &observed,
                        target,
                        headers,
                        body,
                    },
                    &issuer,
                    NOW,
                )
                .unwrap_err();
            assert_eq!(
                refused,
                SubstitutionRefusal::PlaceholderOutsideHeaderValues { location },
                "{location}"
            );
        }
        assert_eq!(relay.lend_count(), 0);
        // Only the authenticating header is substituted; `X-Pair` is refused
        // unread.
        let substitute = |relay: &mut ConnectorRelay, headers: &[(String, String)]| {
            relay.substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/q",
                    headers,
                    body: b"",
                },
                &issuer,
                NOW,
            )
        };
        let pair = vec![(
            "X-Pair".to_string(),
            format!("a={placeholder};b={placeholder}"),
        )];
        assert_eq!(
            substitute(&mut relay, &pair).unwrap_err(),
            SubstitutionRefusal::PlaceholderOutsideAuthHeader {
                header: "x-pair".into(),
                reference: "quickbooks:qbo-oauth".into(),
                expected: "authorization".into(),
            }
        );
        assert_eq!(relay.lend_count(), 0);
        // The authenticating header is substituted, and the request's response
        // check holds the secret it was given.
        let mut served = substitute(&mut relay, &good).unwrap();
        let wire: Vec<_> = served.headers().collect();
        assert_eq!(
            wire,
            vec![
                ("accept", "application/json"),
                ("authorization", format!("Bearer {ACCESS_OLD}").as_str())
            ]
        );
        assert_eq!(relay.lend_count(), 1);
        let guard = served.take_echo_guard();
        assert!(guard.check_body(format!("echo: Bearer {ACCESS_OLD}").as_bytes()).is_err());
        guard.check_body(b"{\"ok\":true}").expect("an answer without it passes");
        assert!(
            served.echo_guard().is_empty(),
            "taking the guard leaves an empty one"
        );
        // A request without a placeholder has an empty response check.
        let plain = vec![("Accept".to_string(), "application/json".to_string())];
        assert!(substitute(&mut relay, &plain).unwrap().echo_guard().is_empty());
    }

    /// A placeholder is substituted only into the one header its
    /// credential authenticates with (`Authorization: Bearer <placeholder>`
    /// for a binding that declares nothing else). In any other header, where
    /// an upstream may reflect it, it is refused before the secret is read:
    /// the lend counter stays zero, so the secret never reaches the upstream.
    /// The authenticating header in another form, or sent twice, is refused
    /// too. The control changes one variable: the placeholder in the
    /// authenticating header alone is substituted.
    #[test]
    fn a_placeholder_outside_the_credentials_auth_header_is_refused_before_the_secret_is_read() {
        let (mut relay, placeholder) =
            qbo_relay(tokens(ACCESS_OLD, Some(REFRESH_OLD), Some(NOW + 9999)));
        let issuer = RecordingIssuer::default();
        let bearer = format!("Bearer {placeholder}");
        /// What a case shows, its headers and the refusal's id.
        type Case<'a> = (&'a str, Vec<(String, String)>, &'a str);
        let cases: Vec<Case<'_>> = vec![
            (
                "a reflected header beside the authenticating one",
                vec![
                    ("Authorization".to_string(), bearer.clone()),
                    ("X-Pair".to_string(), format!("a={placeholder};b=1")),
                ],
                "broker_ref_outside_auth_header",
            ),
            (
                "a vendor-style key header alone",
                vec![("X-Api-Key".to_string(), placeholder.clone())],
                "broker_ref_outside_auth_header",
            ),
            (
                "the authenticating header without its scheme",
                vec![("Authorization".to_string(), placeholder.clone())],
                "broker_ref_auth_header_malformed",
            ),
            (
                "another scheme",
                vec![("Authorization".to_string(), format!("Token {placeholder}"))],
                "broker_ref_auth_header_malformed",
            ),
            (
                "text after the placeholder",
                vec![("Authorization".to_string(), format!("{bearer} x"))],
                "broker_ref_auth_header_malformed",
            ),
            (
                "the placeholder twice in one value",
                vec![(
                    "Authorization".to_string(),
                    format!("Bearer {placeholder} {placeholder}"),
                )],
                "broker_ref_auth_header_malformed",
            ),
            (
                "the authenticating header sent twice",
                vec![
                    ("Authorization".to_string(), bearer.clone()),
                    ("authorization".to_string(), bearer.clone()),
                ],
                "broker_ref_auth_header_malformed",
            ),
        ];
        for (what, headers, id) in &cases {
            let refused = call(&mut relay, &issuer, QBO, headers, NOW)
                .err()
                .unwrap_or_else(|| panic!("{what}: must be refused"));
            assert_eq!(refused.id(), *id, "{what}");
            assert!(!refused.to_string().contains(ACCESS_OLD), "{what}");
            assert_eq!(relay.lend_count(), 0, "{what}: the secret was read");
        }
        assert!(issuer.calls.borrow().is_empty());

        // The control: the authenticating header alone, the scheme in any case
        // and the other header without a placeholder, is substituted there only.
        let headers = vec![
            (
                "authorization".to_string(),
                format!("bearer  {placeholder}"),
            ),
            ("X-Pair".to_string(), "a=1".to_string()),
        ];
        let served = call(&mut relay, &issuer, QBO, &headers, NOW).expect("served");
        let wire: Vec<(&str, &str)> = served.headers().collect();
        assert_eq!(
            wire,
            vec![
                ("authorization", format!("bearer  {ACCESS_OLD}").as_str()),
                ("x-pair", "a=1"),
            ]
        );
        assert_eq!(served.injected_header_names(), vec!["authorization"]);
        assert_eq!(relay.lend_count(), 1);
    }

    #[test]
    fn unknown_cross_connector_and_unsafe_secrets_fail_closed() {
        let mut relay = ConnectorRelay::new();
        relay
            .register_static("qbo-key", quickbooks_policy(), "QBO-SECRET".into())
            .unwrap();
        // HubSpot's key is bound to a header of its own, so one request can
        // carry both placeholders, each in its own binding's header.
        let hubspot = ConnectorEgressPolicy::new(
            "hubspot",
            &hosts(&["api.hubapi.com", "quickbooks.api.intuit.com"]),
            &[],
        )
        .unwrap()
        .with_auth_header(ConnectorAuthHeader::named("X-Hub-Key").unwrap());
        relay.register_static("hub-key", hubspot, "HUB-SECRET".into()).unwrap();
        relay
            .register_static(
                "evil-key",
                ConnectorEgressPolicy::new("injected", &hosts(&["api.example.com"]), &[]).unwrap(),
                "line1\r\nX-Injected: 1".into(),
            )
            .unwrap();
        let issuer = RecordingIssuer::default();
        // `ph` goes into its binding's header: X-Hub-Key for HubSpot's, the
        // bearer Authorization for every other.
        let header_for = |ph: &str| {
            if ph.contains(":hubspot:") {
                ("X-Hub-Key".to_string(), ph.to_string())
            } else {
                ("Authorization".to_string(), format!("Bearer {ph}"))
            }
        };
        let send_all = |relay: &mut ConnectorRelay, host: &str, phs: &[&str]| {
            let headers: Vec<(String, String)> = phs.iter().map(|ph| header_for(ph)).collect();
            let observed = ObservedEgress::to(host);
            relay.substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/",
                    headers: &headers,
                    body: b"",
                },
                &issuer,
                NOW,
            )
        };
        let send = |relay: &mut ConnectorRelay, host: &str, ph: &str| send_all(relay, host, &[ph]);
        // Unknown binding.
        assert_eq!(
            send(&mut relay, QBO, "ah_broker_ref:quickbooks:nope").unwrap_err(),
            SubstitutionRefusal::UnknownPlaceholder {
                reference: "quickbooks:nope".into()
            }
        );
        // The hubspot placeholder to an unrelated host, and quickbooks' to
        // hubspot's.
        assert_eq!(
            send(
                &mut relay,
                "api.example.com",
                "ah_broker_ref:hubspot:hub-key"
            )
            .unwrap_err()
            .id(),
            "broker_ref_destination_refused"
        );
        assert_eq!(
            send(
                &mut relay,
                "api.hubapi.com",
                "ah_broker_ref:quickbooks:qbo-key"
            )
            .unwrap_err()
            .id(),
            "broker_ref_destination_refused"
        );
        // Two placeholders for two connectors in one request, each in its own
        // header: BOTH must be releasable. HubSpot's host does not release
        // quickbooks' key.
        let two = [
            "ah_broker_ref:quickbooks:qbo-key",
            "ah_broker_ref:hubspot:hub-key",
        ];
        assert_eq!(
            send_all(&mut relay, "api.hubapi.com", &two).unwrap_err().id(),
            "broker_ref_destination_refused"
        );
        assert_eq!(relay.lend_count(), 0);
        // A secret with CR/LF cannot become a header (response splitting).
        assert_eq!(
            send(
                &mut relay,
                "api.example.com",
                "ah_broker_ref:injected:evil-key"
            )
            .unwrap_err()
            .id(),
            "broker_ref_secret_not_header_safe"
        );
        // The control: the matching host is served, and a host both bindings
        // allow gets both, each in its own header.
        assert!(send(&mut relay, QBO, "ah_broker_ref:quickbooks:qbo-key").is_ok());
        let both = send_all(&mut relay, QBO, &two).expect("both releasable");
        assert_eq!(
            both.headers().collect::<Vec<_>>(),
            vec![
                ("authorization", "Bearer QBO-SECRET"),
                ("x-hub-key", "HUB-SECRET")
            ]
        );
        for secret in ["QBO-SECRET", "HUB-SECRET"] {
            assert!(
                both.echo_guard().check_body(secret.as_bytes()).is_err(),
                "{secret}"
            );
        }
    }

    /// A binding to a named header takes the placeholder as that
    /// header's whole value, and only there; the bearer `Authorization` is not
    /// its header. The name is validated when the binding is made.
    #[test]
    fn a_named_auth_header_binding_is_honoured_and_each_binding_keeps_its_own_header() {
        let issuer = RecordingIssuer::default();
        let mut relay = ConnectorRelay::new();
        let policy = ConnectorEgressPolicy::new("acme", &hosts(&["api.acme.test"]), &[])
            .unwrap()
            .with_auth_header(ConnectorAuthHeader::named("X-Api-Key").unwrap());
        let reference = relay.register_static("acme-key", policy, "ACME-SECRET".into()).unwrap();
        let ph = reference.placeholder();
        let observed = ObservedEgress::to("api.acme.test");
        let mut send = |headers: Vec<(String, String)>| {
            relay.substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/",
                    headers: &headers,
                    body: b"",
                },
                &issuer,
                NOW,
            )
        };
        let served = send(vec![("x-api-key".into(), format!(" {ph} "))]).expect("served");
        assert_eq!(
            served.headers().collect::<Vec<_>>(),
            vec![("x-api-key", " ACME-SECRET ")]
        );
        assert_eq!(served.injected_header_names(), vec!["x-api-key"]);
        for (headers, id) in [
            (
                vec![("Authorization".to_string(), format!("Bearer {ph}"))],
                "broker_ref_outside_auth_header",
            ),
            (
                vec![("X-Api-Key".to_string(), format!("Bearer {ph}"))],
                "broker_ref_auth_header_malformed",
            ),
            (
                vec![
                    ("X-Api-Key".to_string(), ph.clone()),
                    ("x-api-key".to_string(), "other".to_string()),
                ],
                "broker_ref_auth_header_malformed",
            ),
        ] {
            assert_eq!(send(headers.clone()).unwrap_err().id(), id, "{headers:?}");
        }
        assert_eq!(relay.lend_count(), 1);

        assert_eq!(
            ConnectorAuthHeader::named("X-Api-Key").unwrap(),
            ConnectorAuthHeader::Named("x-api-key".into())
        );
        assert_eq!(ConnectorAuthHeader::default(), ConnectorAuthHeader::Bearer);
        assert_eq!(ConnectorAuthHeader::Bearer.header_name(), "authorization");
        let too_long = "x".repeat(ConnectorAuthHeader::MAX_NAME_LEN + 1);
        for bad in [
            "",
            "bad name",
            "x:y",
            "Host",
            "content-length",
            "Transfer-Encoding",
            "Proxy-Authorization",
            "Cookie",
            "ah-broker-target-host",
            too_long.as_str(),
        ] {
            assert_eq!(
                ConnectorAuthHeader::named(bad).unwrap_err().id(),
                "connector_policy_invalid_auth_header",
                "{bad:?}"
            );
        }
        // The binding survives the manifest-host intersection.
        let policy =
            ConnectorEgressPolicy::new("acme", &hosts(&["a.acme.test", "b.acme.test"]), &[])
                .unwrap()
                .with_auth_header(ConnectorAuthHeader::named("X-Api-Key").unwrap());
        assert_eq!(
            policy.intersect_hosts(&hosts(&["b.acme.test"])).unwrap().auth_header(),
            policy.auth_header()
        );
    }

    #[test]
    fn a_request_without_placeholders_passes_through_untouched() {
        let mut relay = ConnectorRelay::new();
        let issuer = RecordingIssuer::default();
        // Even to a host no connector knows, and with no bindings at all.
        let observed = ObservedEgress::to("example.org");
        let headers = vec![(
            "Authorization".to_string(),
            "Bearer user-supplied".to_string(),
        )];
        let served = relay
            .substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/",
                    headers: &headers,
                    body: b"x",
                },
                &issuer,
                NOW,
            )
            .unwrap();
        assert!(served.destination().is_none());
        assert!(served.injected_header_names().is_empty());
        assert_eq!(
            served.headers().collect::<Vec<_>>(),
            vec![("authorization", "Bearer user-supplied")]
        );
        assert_eq!(relay.lend_count(), 0);
        // The header cap is enforced before any scan.
        let many: Vec<(String, String)> =
            (0..=MAX_HEADERS).map(|i| (format!("h{i}"), "v".to_string())).collect();
        let refused = relay
            .substitute(
                &EgressRequest {
                    observed: &observed,
                    target: "/",
                    headers: &many,
                    body: b"",
                },
                &issuer,
                NOW,
            )
            .unwrap_err();
        assert_eq!(
            refused,
            SubstitutionRefusal::TooManyHeaders {
                count: MAX_HEADERS + 1
            }
        );
    }

    #[test]
    fn every_substitution_refusal_has_a_unique_id() {
        let all = [
            SubstitutionRefusal::MalformedPlaceholder,
            SubstitutionRefusal::TooManyPlaceholders,
            SubstitutionRefusal::TooManyHeaders { count: 0 },
            SubstitutionRefusal::PlaceholderOutsideHeaderValues { location: "body" },
            SubstitutionRefusal::PlaceholderOutsideAuthHeader {
                header: String::new(),
                reference: String::new(),
                expected: String::new(),
            },
            SubstitutionRefusal::AuthHeaderMalformed {
                header: String::new(),
                reference: String::new(),
                reason: "repeated",
            },
            SubstitutionRefusal::UnknownPlaceholder {
                reference: String::new(),
            },
            SubstitutionRefusal::Destination {
                reference: String::new(),
                refusal: ConnectorRefusal::SniMissing,
            },
            SubstitutionRefusal::TokenExpiredNoRefresh {
                reference: String::new(),
            },
            SubstitutionRefusal::TokenRefreshFailed {
                reference: String::new(),
                cause: "x",
            },
            SubstitutionRefusal::SecretNotHeaderSafe {
                reference: String::new(),
            },
        ];
        let mut ids: Vec<&str> = all.iter().map(SubstitutionRefusal::id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        for refusal in &all {
            assert!(refusal.to_string().starts_with(refusal.id()));
        }
    }
}
