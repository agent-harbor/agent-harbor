// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Issue **#393**, the request half: a connector credential is substituted into
//! **one** header, the auth header its binding names, and nowhere else.
//!
//! # The defect this pins
//!
//! [`ConnectorRelay::substitute`] used to put the real secret into **any**
//! header value that carried the placeholder. A sandbox (or a hostile connector
//! server) could therefore write `X-Echo: ah_broker_ref:<svc>:<cred>`, or put
//! the placeholder in `User-Agent`, `Referer` or a cookie, and send it to an
//! allowlisted host that reflects that header back: an echo endpoint, an error
//! message quoting the request, a request log the API exposes. The answer then
//! carried the raw token to the very process the placeholder exists to keep it
//! from. The response half of the fix (the echo is scanned and redacted) is
//! `t_connector_secret_never_echoes_back`.
//!
//! # What the binding is
//!
//! `Authorization` unless the connector's policy names its vendor's header
//! (`ConnectorEgressPolicy::with_auth_header`, exercised in the response-half
//! file because it is new API). A placeholder in any other header, more than
//! once in one request, or in the target, body or a header name is refused
//! **before** any secret is read, so `lend_count` stays zero on every refusal.
//!
//! Every test here drives the crate's public API only, and the secret is a
//! labelled dummy.

// The library is `#![cfg(unix)]`.
#![cfg(unix)]

mod support;

use ah_credential_broker::destination::{ConnectorEgressPolicy, ObservedEgress};
use ah_credential_broker::relay::{
    ConnectorRelay, EgressRequest, OAuthTokenService, PersistError, PersistRequest, RefreshRequest,
    RefreshedTokens, SubstitutedRequest, SubstitutionRefusal, TokenRefreshError,
};

/// The dummy secret. Distinctive, so any appearance of it is unambiguous.
const SECRET: &str = "sk_test_DUMMY_393_binding_0123456789abcdef";
const SERVICE: &str = "saas-echo";
const CREDENTIAL: &str = "api-key";
const HOST: &str = "api.saas-echo.test";

/// Static bindings never refresh; a call would be a defect.
struct NoRefresh;

impl OAuthTokenService for NoRefresh {
    fn refresh(&self, _: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError> {
        panic!("a static binding must never be refreshed");
    }

    fn persist(&self, _: &PersistRequest<'_>) -> Result<(), PersistError> {
        panic!("a static binding must never be persisted");
    }
}

/// One request header line, name then value, as the relay receives it.
type Header = (String, String);

fn relay() -> (ConnectorRelay, String) {
    let mut relay = ConnectorRelay::new();
    let policy =
        ConnectorEgressPolicy::new(SERVICE, &[HOST.to_string()], &[]).expect("policy builds");
    let reference = relay
        .register_static(CREDENTIAL, policy, SECRET.to_string())
        .expect("binding registers");
    (relay, reference.placeholder())
}

fn send(
    relay: &mut ConnectorRelay,
    target: &str,
    headers: &[Header],
    body: &[u8],
) -> Result<SubstitutedRequest, SubstitutionRefusal> {
    let observed = ObservedEgress::to(HOST);
    relay.substitute(
        &EgressRequest {
            observed: &observed,
            target,
            headers,
            body,
        },
        &NoRefresh,
        1_000_000,
    )
}

fn header(name: &str, value: &str) -> Header {
    (name.to_string(), value.to_string())
}

/// Everything the request would put on the wire, for "the secret is not in it".
fn wire_text(served: &SubstitutedRequest) -> String {
    served
        .headers()
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn connector_placeholder_outside_the_bound_auth_header_is_refused_before_any_secret_is_read() {
    let mut log = support::TestLog::new("t_connector_placeholder_outside_auth_header");
    let (mut relay, placeholder) = relay();
    // Headers an API commonly reflects: in an echo, in an error message, or in
    // a request log it exposes. None of them is the binding's auth header.
    let reflected = [
        "X-Echo",
        "X-Pair",
        "User-Agent",
        "Referer",
        "Cookie",
        "X-Request-Id",
        "Proxy-Authorization",
    ];
    for name in reflected {
        let headers = vec![
            header("Accept", "application/json"),
            header(name, &format!("Bearer {placeholder}")),
        ];
        let outcome = send(&mut relay, "/v1/echo", &headers, b"");
        // Whether the secret reached the wire, never the wire itself.
        log.line(format!(
            "{name}: {:?}",
            outcome.as_ref().map(|served| wire_text(served).contains(SECRET))
        ));
        match outcome {
            Err(refused) => assert_eq!(
                refused.id(),
                "broker_ref_outside_auth_header",
                "{name}: wrong refusal {refused}"
            ),
            Ok(served) => {
                log.announce();
                panic!(
                    "{name}: the placeholder was substituted outside the auth header \
                     (secret on the wire: {})",
                    wire_text(&served).contains(SECRET)
                );
            }
        }
    }
    // The same placeholder in the right header AND a reflected one: the request
    // is refused as a whole, not half-substituted.
    let both = vec![
        header("Authorization", &format!("Bearer {placeholder}")),
        header("X-Echo", &placeholder),
    ];
    let refused =
        send(&mut relay, "/v1/echo", &both, b"").map(|served| wire_text(&served).contains(SECRET));
    log.line(format!("authorization + x-echo: {refused:?}"));
    assert_eq!(
        refused.as_ref().err().map(SubstitutionRefusal::id),
        Some("broker_ref_outside_auth_header"),
        "a request carrying the placeholder in a reflected header must be refused whole"
    );
    assert_eq!(
        relay.lend_count(),
        0,
        "no refusal may read the secret first"
    );
}

#[test]
fn connector_placeholder_repeated_in_one_request_is_refused() {
    let mut log = support::TestLog::new("t_connector_placeholder_repeated");
    let (mut relay, placeholder) = relay();
    let attempts: [Vec<Header>; 2] = [
        // Twice in the auth header's value.
        vec![header(
            "Authorization",
            &format!("Bearer {placeholder} {placeholder}"),
        )],
        // Two auth header lines.
        vec![
            header("Authorization", &format!("Bearer {placeholder}")),
            header("authorization", &format!("Bearer {placeholder}")),
        ],
    ];
    for headers in &attempts {
        let outcome = send(&mut relay, "/v1/echo", headers, b"")
            .map(|served| served.injected_header_names().len());
        log.line(format!("{} header(s): {outcome:?}", headers.len()));
        assert_eq!(
            outcome.as_ref().err().map(SubstitutionRefusal::id),
            Some("broker_ref_repeated_placeholder"),
            "a credential is substituted at most once per request: {headers:?}"
        );
    }
    assert_eq!(relay.lend_count(), 0);
}

#[test]
fn connector_placeholder_in_the_target_the_body_or_a_header_name_is_still_refused() {
    let mut log = support::TestLog::new("t_connector_placeholder_outside_header_values");
    let (mut relay, placeholder) = relay();
    let auth = vec![header("Authorization", &format!("Bearer {placeholder}"))];
    let query = format!("/v1/echo?token={placeholder}");
    let body = format!("{{\"token\":\"{placeholder}\"}}");
    let attempts: [(&str, &str, Vec<Header>, &[u8]); 3] = [
        ("target", query.as_str(), auth.clone(), b""),
        ("body", "/v1/echo", auth.clone(), body.as_bytes()),
        (
            "header_name",
            "/v1/echo",
            vec![header("ah_broker_ref", &format!("{SERVICE}:{CREDENTIAL}"))],
            b"",
        ),
    ];
    for (location, target, headers, body) in attempts {
        let outcome = send(&mut relay, target, &headers, body)
            .map(|served| served.injected_header_names().len());
        log.line(format!("{location}: {outcome:?}"));
        assert_eq!(
            outcome.err(),
            Some(SubstitutionRefusal::PlaceholderOutsideHeaderValues { location }),
            "{location}"
        );
    }
    assert_eq!(relay.lend_count(), 0);
}

/// The control: the binding's own header still carries the credential, exactly
/// once, and no other header is changed.
#[test]
fn connector_bound_auth_header_carries_the_credential() {
    let mut log = support::TestLog::new("t_connector_bound_auth_header_control");
    let (mut relay, placeholder) = relay();
    let headers = vec![
        header("Accept", "application/json"),
        header("Authorization", &format!("Bearer {placeholder}")),
        header("X-Echo", "not a credential"),
    ];
    let served = send(&mut relay, "/v1/echo", &headers, b"{}").expect("the auth header is served");
    let wire: Vec<(&str, &str)> = served.headers().collect();
    log.line(format!(
        "injected into {:?}",
        served.injected_header_names()
    ));
    assert_eq!(
        wire,
        vec![
            ("accept", "application/json"),
            ("authorization", format!("Bearer {SECRET}").as_str()),
            ("x-echo", "not a credential"),
        ]
    );
    assert_eq!(served.injected_header_names(), vec!["authorization"]);
    assert_eq!(relay.lend_count(), 1);
}
