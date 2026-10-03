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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::destination::ProviderEndpoint;
    use crate::egress::dispatch;
    use crate::vault::CredentialVault;

    fn header(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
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
