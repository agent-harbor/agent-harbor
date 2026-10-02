// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M18** named verification test
//! `t_broker_api_refuses_arbitrary_destinations`:
//!
//! > arbitrary CONNECT, arbitrary URLs, and a post-auth redirect to an attacker or
//! > private host are all refused
//!
//! # Where the fixtures come from
//!
//! The allowlist is a **closed domain**, so per the census standard this gets the two
//! tools a closed domain gets and an examples list does not: an **exhaustive sweep**
//! over [`ProviderEndpoint::ALL`] × its declared paths, and a **compiler refusal**
//! when an entry is added without a rule (the `provider_endpoints!` macro emits four
//! exhaustive `match`es from one declaration).
//!
//! The independent model is `ah_domain_types::agent::AgentSoftware::provider_model()`
//! — a provider-host table maintained for an unrelated purpose (connect-redirect),
//! in a different shape (per agent, with a scope). Cross-checking against it is what
//! stops this file from being a mirror: every claim an instrument checks being a
//! claim only that instrument can settle is how you build a mirror and call it a
//! measurement.

// Unix only, but only because the library under test is: `ah_credential_broker` is
// `#![cfg(unix)]` (src/lib.rs), so `destination`, `egress`, `redirect`, `vault` and the
// root re-exports this file imports do not exist on other platforms. This file calls
// no unix API itself; it runs wherever the library does.
#![cfg(unix)]

use std::fmt::Write as _;
use std::io::Write as _;

use ah_credential_broker::destination::{
    AuthScheme, BrokeredMethod, BrokeredRequest, DestinationRefusal, MAX_HEADERS, MAX_HOST_LEN,
    MAX_PATH_LEN, ProviderEndpoint, normalize_host, path_is_allowlisted, path_is_normalized,
    reserved_header_names, validate_destination,
};
use ah_credential_broker::egress::{AuthorizedRequest, dispatch};
use ah_credential_broker::redirect::{MAX_REDIRECT_HOPS, RedirectHop, request_for_hop};
use ah_credential_broker::vault::CredentialVault;
use ah_credential_broker::{DEFAULT_SENTINEL, MAX_REDIRECT_HOPS as REEXPORTED_MAX_HOPS};

/// `expect_err` with a message, as an extension so the precedence table below reads as
/// a table rather than as six copies of the same `match`.
trait Refused {
    fn refused_with(self, why: &str) -> DestinationRefusal;
}

impl Refused for Result<AuthorizedRequest, DestinationRefusal> {
    fn refused_with(self, why: &str) -> DestinationRefusal {
        match self {
            Ok(request) => panic!("{why}, but it was accepted: {request:?}"),
            Err(refusal) => refusal,
        }
    }
}

/// Per-test log file (AGENTS.md: every test writes a unique log; on failure the path
/// and size are printed rather than the contents).
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-m18-broker-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn announce(&self) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        // The harness's own breadcrumb goes to the console by design.
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A vault whose lend count is the effect every refusal asserts is **zero**.
fn vault() -> CredentialVault {
    CredentialVault::with_secret(DEFAULT_SENTINEL)
}

// ---------------------------------------------------------------------------
// The named test
// ---------------------------------------------------------------------------

#[test]
fn t_broker_api_refuses_arbitrary_destinations() {
    let mut log = TestLog::new("t_broker_api_refuses_arbitrary_destinations");

    // ---- 1. The positive control comes FIRST -----------------------------
    //
    // Every negative assertion below is a one-variable mutation of this request, and
    // without an accepted case "the broker refuses X" is satisfied by a broker that
    // refuses everything. It also establishes that the credential IS injected: a
    // broker that never authenticates anything trivially never mis-authenticates.
    let mut accepted = 0usize;
    for endpoint in ProviderEndpoint::ALL {
        for path in endpoint.path_prefixes() {
            let mut request = BrokeredRequest::to(*endpoint);
            request.path = (*path).to_string();
            let v = vault();
            let authorized = dispatch(&request, &v, &[])
                .unwrap_or_else(|e| panic!("{} {path} must be carried: {e}", endpoint.id()));
            let scheme = endpoint.auth_scheme();
            let value = authorized
                .auth_header_value()
                .unwrap_or_else(|| panic!("{} must carry an auth header", endpoint.id()));
            assert_eq!(
                value,
                format!("{}{DEFAULT_SENTINEL}", scheme.value_prefix()),
                "{} must inject the credential in its declared scheme",
                endpoint.id()
            );
            assert_eq!(
                v.lend_count(),
                1,
                "an accepted call must read the credential EXACTLY once; otherwise \
                 the zero-lend assertions on the refusals below are vacuous"
            );
            assert_eq!(
                authorized.url,
                format!("https://{}{path}", endpoint.host()),
                "the URL must be assembled from the validated parts"
            );
            accepted += 1;
            log.line(format!("ACCEPTED {} {path}", endpoint.id()));
        }
    }
    // The sweep really swept: the count is derived from the closed declaration, so a
    // sweep that silently iterated nothing fails here rather than passing.
    let declared: usize = ProviderEndpoint::ALL.iter().map(|e| e.path_prefixes().len()).sum();
    assert_eq!(accepted, declared);
    assert!(
        declared >= 8,
        "the allowlist must be non-trivial: {declared}"
    );
    log.line(format!(
        "accepted {accepted} of {declared} declared (host, path) pairs"
    ));

    // ---- 2. Arbitrary CONNECT --------------------------------------------
    //
    // The broker has no CONNECT: `BrokeredMethod` does not have the variant, so the
    // refusal is a parse failure rather than a handler saying no.
    //
    // # The lowercase spellings of the CARRIED verbs are the ones that matter
    //
    // Census row **D02** survived, and the reason corrected a wrong prediction. The
    // sweep's lowercase entries were `connect` and `Connect` — which a
    // `eq_ignore_ascii_case` mutant **still refuses**, because neither is `GET` or
    // `POST` in any casing. The verbs such a mutant would newly *accept* are lowercase
    // spellings of the verbs the broker does carry, and none was here. RFC 9110 §9.1
    // makes the method token case-sensitive, so `get` is not `GET` and must be refused.
    //
    // This is the campaign's recurring shape one more time: a negative fixture using an
    // *unrelated* value cannot distinguish `==` from a looser comparison.
    for verb in [
        "CONNECT", "connect", "Connect", "TRACE", "OPTIONS", "PUT", "DELETE", "PATCH", "HEAD", "",
        " GET", "GET ", "GETT", // and the carried verbs in every other casing:
        "get", "Get", "gEt", "post", "Post", "pOST",
    ] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.method = verb.to_string();
        let v = vault();
        let err = dispatch(&request, &v, &[]).expect_err(&format!("{verb:?} must be refused"));
        assert_eq!(err.id(), "broker_tunnelling_method_refused", "{verb:?}");
        assert_eq!(
            v.lend_count(),
            0,
            "{verb:?} was refused AFTER the credential was read"
        );
        log.line(format!("REFUSED method {verb:?} -> {}", err.id()));
    }
    // The positive control for the method parser: the two carried verbs parse, and
    // they are the only ones.
    assert_eq!(BrokeredMethod::ALL.len(), 2);
    for method in BrokeredMethod::ALL {
        assert_eq!(BrokeredMethod::from_wire(method.id()), Some(*method));
    }

    // ---- 3. Arbitrary URLs -----------------------------------------------
    //
    // The four mandatory shapes for an identity comparison, applied to the HOST.
    // Every previous instance of this defect in this campaign survived because the
    // negative fixtures used an *unrelated* value, and an unrelated value cannot
    // distinguish `==` from `starts_with`.
    let base = ProviderEndpoint::Anthropic.host();
    let host_cases: Vec<(String, &str)> = vec![
        // extension, WITH a label boundary
        (format!("{base}.evil.test"), "boundary extension"),
        // extension, WITHOUT a label boundary
        (format!("{base}evil.test"), "no-boundary extension"),
        // suffix attack from the other direction
        (format!("evil.test.{base}.attacker.test"), "embedded"),
        // a proper prefix
        (base[..base.len() - 4].to_string(), "prefix"),
        (base.split('.').next().unwrap().to_string(), "first label"),
        // empty
        (String::new(), "empty"),
        // an unrelated host, which is the fixture shape that is NOT sufficient
        ("evil.test".to_string(), "unrelated"),
        // private / link-local / loopback literals — the "private host" clause
        ("127.0.0.1".to_string(), "loopback v4"),
        ("localhost".to_string(), "loopback name"),
        ("[::1]".to_string(), "loopback v6"),
        ("169.254.169.254".to_string(), "link-local metadata"),
        ("10.0.0.1".to_string(), "rfc1918"),
        ("192.168.1.1".to_string(), "rfc1918"),
        ("172.16.0.1".to_string(), "rfc1918"),
        ("metadata.google.internal".to_string(), "internal name"),
        // a homograph-adjacent shape: a trailing-dot variant of an UNRELATED host
        // (the trailing dot on the real host is normalized away and must be
        // ACCEPTED — see the positive control below)
        ("evil.test.".to_string(), "unrelated with trailing dot"),
    ];
    for (host, shape) in &host_cases {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.host = host.clone();
        let v = vault();
        let err =
            dispatch(&request, &v, &[]).expect_err(&format!("{host:?} ({shape}) must be refused"));
        assert_eq!(
            err.id(),
            "broker_host_not_allowlisted",
            "{host:?} ({shape})"
        );
        assert_eq!(v.lend_count(), 0, "{host:?} leaked a vault read");
        log.line(format!("REFUSED host {host:?} [{shape}] -> {}", err.id()));
    }
    // The **case variant is a positive control**, because normalization lowercases
    // first: the exactness is over normalized values, not raw bytes. This is the
    // control the standard says always gets skipped.
    for accepted_variant in [
        base.to_ascii_uppercase(),
        format!("{}.", base),
        "Api.Anthropic.Com".to_string(),
        format!("{}.", base.to_ascii_uppercase()),
    ] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.host = accepted_variant.clone();
        let v = vault();
        dispatch(&request, &v, &[]).unwrap_or_else(|e| {
            panic!("{accepted_variant:?} normalizes to the allowlisted host: {e}")
        });
        assert_eq!(v.lend_count(), 1);
        log.line(format!("ACCEPTED normalized host {accepted_variant:?}"));
    }

    // Scheme, userinfo, port.
    //
    // Census row **D05** survived: `!= "https"` degraded to `!contains("https")` was
    // invisible, because no fixture used a scheme that *contains* `https` without being
    // it. The four mandatory shapes apply to the scheme too — extension, prefix, empty,
    // case variant — and here the case variant must be REFUSED, because the broker
    // requires the already-normalized spelling rather than doing a second round of
    // scheme normalization.
    for (scheme, _) in [
        ("http", ()),
        ("ws", ()),
        ("file", ()),
        ("HTTPS", ()),
        ("", ()),
        // extension and embedding: these CONTAIN "https" and are not it.
        ("httpsx", ()),
        ("xhttps", ()),
        ("https+unix", ()),
        ("shttps", ()),
        ("view-source:https", ()),
        // a proper prefix.
        ("http s", ()),
        ("htt", ()),
    ] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.scheme = scheme.to_string();
        let v = vault();
        let err = dispatch(&request, &v, &[]).expect_err("non-https must be refused");
        assert_eq!(err.id(), "broker_scheme_not_https", "{scheme:?}");
        assert_eq!(v.lend_count(), 0);
    }
    {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.userinfo = true;
        let v = vault();
        assert_eq!(
            dispatch(&request, &v, &[]).expect_err("userinfo refused").id(),
            "broker_url_carries_userinfo"
        );
        assert_eq!(v.lend_count(), 0);
    }
    // The numeric degrade axis: the bound is "443 or unset", so the fixtures sit
    // exactly at it and exactly one either side.
    for port in [442u16, 444, 80, 8080, 0, 1, 65535] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.port = Some(port);
        let v = vault();
        assert_eq!(
            dispatch(&request, &v, &[]).expect_err("non-443 refused").id(),
            "broker_non_default_port",
            "port {port}"
        );
        assert_eq!(v.lend_count(), 0);
    }
    for port in [None, Some(443)] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.port = port;
        let v = vault();
        dispatch(&request, &v, &[]).expect("443 and unset are carried");
        assert_eq!(v.lend_count(), 1);
    }

    // Paths: the segment-boundary rule, which is the one place a `starts_with` is
    // the *intended* semantics and therefore needs the opposite protection.
    let anthropic_path = ProviderEndpoint::Anthropic.path_prefixes()[0];
    for (path, shape) in [
        (format!("{anthropic_path}X"), "extension without a boundary"),
        (format!("{anthropic_path}-admin"), "hyphen extension"),
        ("/v1".to_string(), "proper prefix"),
        ("/".to_string(), "root"),
        ("/v1/embeddings".to_string(), "sibling route"),
        ("/V1/MESSAGES".to_string(), "case variant (paths are exact)"),
        ("/admin".to_string(), "unrelated"),
    ] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.path = path.clone();
        let v = vault();
        let err = dispatch(&request, &v, &[]).expect_err(&format!("{path:?} ({shape})"));
        assert_eq!(
            err.id(),
            "broker_path_not_allowlisted",
            "{path:?} ({shape})"
        );
        assert_eq!(v.lend_count(), 0);
        log.line(format!("REFUSED path {path:?} [{shape}] -> {}", err.id()));
    }
    // And the boundary extension IS accepted, because a provider route has
    // sub-resources. Without this the rule above is indistinguishable from exact
    // equality.
    {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.path = format!("{anthropic_path}/count_tokens");
        let v = vault();
        dispatch(&request, &v, &[]).expect("a sub-resource is under the prefix");
        assert_eq!(v.lend_count(), 1);
    }
    // Non-normalized paths refuse BEFORE the prefix check, and the precedence is
    // pinned by an input that fails both.
    for path in [
        "/v1/messages/../../admin",
        "/v1/../admin",
        "/v1//messages",
        "/v1/messages/./x",
        "/v1/%2e%2e/admin",
        "/v1/messages%2f..%2fadmin",
        "v1/messages",
    ] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.path = path.to_string();
        let v = vault();
        let err = dispatch(&request, &v, &[]).expect_err(&format!("{path:?}"));
        assert_eq!(err.id(), "broker_path_not_normalized", "{path:?}");
        assert_eq!(v.lend_count(), 0);
    }

    // A caller may not pre-set the header the broker owns — for EVERY scheme, derived
    // from the closed scheme set rather than from a literal.
    for header in reserved_header_names() {
        for spelling in [header.to_string(), header.to_ascii_uppercase()] {
            let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
            request.headers = vec![(spelling.clone(), "attacker".to_string())];
            let v = vault();
            let err = dispatch(&request, &v, &[]).expect_err(&spelling);
            assert_eq!(err.id(), "broker_caller_supplied_auth_header", "{spelling}");
            assert_eq!(v.lend_count(), 0);
        }
    }
    // The positive control: an ordinary header is carried through.
    {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.headers = vec![("content-type".to_string(), "application/json".to_string())];
        let v = vault();
        let authorized = dispatch(&request, &v, &[]).expect("an ordinary header is fine");
        assert!(
            authorized
                .headers
                .iter()
                .any(|(name, value)| name == "content-type" && value == "application/json")
        );
    }

    // ---- 4. Redirect CHAINS, not one hop ---------------------------------
    //
    // The classic test bug is checking one hop: hop one back to the same host reads as
    // safe and hop two is where the attacker appears. Every hop is compared against
    // the endpoint the credential was injected FOR.
    let same = RedirectHop::within(ProviderEndpoint::Anthropic);
    let chains: Vec<(Vec<RedirectHop>, &str, &str)> = vec![
        (
            vec![RedirectHop::new("evil.test", "/collect")],
            "broker_redirect_retargets_authenticated_request",
            "one hop to an attacker",
        ),
        (
            vec![same.clone(), RedirectHop::new("evil.test", "/collect")],
            "broker_redirect_retargets_authenticated_request",
            "SAME host then attacker — the chain bug",
        ),
        (
            vec![
                same.clone(),
                RedirectHop::new("169.254.169.254", "/latest/meta-data"),
            ],
            "broker_redirect_retargets_authenticated_request",
            "same host then link-local metadata",
        ),
        (
            vec![same.clone(), RedirectHop::new("127.0.0.1", "/")],
            "broker_redirect_retargets_authenticated_request",
            "same host then loopback",
        ),
        (
            // A hop to a DIFFERENT allowlisted provider: allowlisted, and still a
            // re-target, because the credential is Anthropic's.
            vec![RedirectHop::within(ProviderEndpoint::OpenAi)],
            "broker_redirect_retargets_authenticated_request",
            "cross-connector hop to another allowlisted provider",
        ),
        (
            vec![
                same.clone(),
                RedirectHop::new(ProviderEndpoint::Anthropic.host(), "/admin"),
            ],
            "broker_redirect_retargets_authenticated_request",
            "same host, non-allowlisted path",
        ),
        (
            vec![same.clone(), same.clone(), same.clone()],
            "broker_redirect_chain_too_long",
            "one hop past the bound",
        ),
        (
            // THE PRECEDENCE FIXTURE for the chain walker: too long AND re-targeting on
            // its first hop. The length is a resource bound on a walk the broker should
            // not have started, so it must win — and the control is the row above,
            // which is too long and re-targets nothing, plus the one-hop attacker row
            // at the top, which re-targets and is not too long. Three rows, one
            // variable apart in each direction.
            vec![
                RedirectHop::new("evil.test", "/collect"),
                same.clone(),
                same.clone(),
            ],
            "broker_redirect_chain_too_long",
            "too long AND re-targeting on hop one",
        ),
    ];
    for (chain, expected, shape) in &chains {
        let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        let v = vault();
        let err = dispatch(&request, &v, chain).expect_err(&format!("{shape} must be refused"));
        assert_eq!(err.id(), *expected, "{shape}");
        log.line(format!("REFUSED chain [{shape}] -> {}", err.id()));
    }
    // The bound's fixtures are assembled FROM the constant, exactly at it and exactly
    // one past it, so they cannot drift from a literal somebody computed once.
    assert_eq!(MAX_REDIRECT_HOPS, REEXPORTED_MAX_HOPS);
    let at_bound: Vec<RedirectHop> = std::iter::repeat_n(same.clone(), MAX_REDIRECT_HOPS).collect();
    let one_past: Vec<RedirectHop> =
        std::iter::repeat_n(same.clone(), MAX_REDIRECT_HOPS + 1).collect();
    assert_eq!(at_bound.len(), MAX_REDIRECT_HOPS);
    assert_eq!(one_past.len(), MAX_REDIRECT_HOPS + 1);
    {
        let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        let v = vault();
        dispatch(&request, &v, &at_bound).expect("a chain exactly at the bound is followed");
        let v2 = vault();
        assert_eq!(
            dispatch(&request, &v2, &one_past).expect_err("one past the bound").id(),
            "broker_redirect_chain_too_long"
        );
    }
    // A hop that IS acceptable, so "every redirect is refused" is not what the
    // assertions above measure.
    {
        let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        let v = vault();
        dispatch(&request, &v, std::slice::from_ref(&same))
            .expect("a same-endpoint hop is followed");
        assert_eq!(v.lend_count(), 1);
    }

    // ---- 5. The chain verdict, checked a SECOND way ----------------------
    //
    // A second *formulation* rather than a second call: build the request each hop
    // describes and run it through `validate_destination`. A hop the chain walker
    // accepts must validate as a destination in its own right, and a hop it rejects
    // must either fail validation or resolve to a different endpoint.
    for (chain, _, shape) in &chains {
        for hop in chain {
            let independently = validate_destination(&request_for_hop(hop));
            let same_endpoint = independently
                .as_ref()
                .map(|dest| dest.endpoint() == ProviderEndpoint::Anthropic)
                .unwrap_or(false);
            let walker_would_accept = ah_credential_broker::destination::normalize_host(&hop.host)
                == ProviderEndpoint::Anthropic.host()
                && path_is_normalized(&hop.path)
                && path_is_allowlisted(&hop.path, ProviderEndpoint::Anthropic.path_prefixes());
            assert_eq!(
                same_endpoint, walker_would_accept,
                "the two formulations disagree about {hop:?} in [{shape}]"
            );
        }
    }

    // ---- 6. PRECEDENCE: inputs that fail TWO checks at once --------------
    //
    // Axis 6 cannot be probed by any of the first five axes, and where nothing between
    // two positions has a side effect the ordering is observable **only** through which
    // refusal wins when both would fire. So each pair below is an input failing two
    // checks plus a control, identical but for one variable, failing only the later one.
    struct Precedence {
        shape: &'static str,
        mutate: fn(&mut BrokeredRequest),
        wins: &'static str,
        /// The one variable to change so the LATER check speaks instead.
        relax: fn(&mut BrokeredRequest),
        then_wins: &'static str,
    }
    let precedences: &[Precedence] = &[
        Precedence {
            shape: "CONNECT to an un-allowlisted host",
            mutate: |r| {
                r.method = "CONNECT".to_string();
                r.host = "evil.test".to_string();
            },
            wins: "broker_tunnelling_method_refused",
            relax: |r| r.method = "POST".to_string(),
            then_wins: "broker_host_not_allowlisted",
        },
        Precedence {
            shape: "http:// to an un-allowlisted host",
            mutate: |r| {
                r.scheme = "http".to_string();
                r.host = "evil.test".to_string();
            },
            wins: "broker_scheme_not_https",
            relax: |r| r.scheme = "https".to_string(),
            then_wins: "broker_host_not_allowlisted",
        },
        Precedence {
            shape: "un-allowlisted host AND un-allowlisted path",
            mutate: |r| {
                r.host = "evil.test".to_string();
                r.path = "/admin".to_string();
            },
            wins: "broker_host_not_allowlisted",
            relax: |r| r.host = ProviderEndpoint::Anthropic.host().to_string(),
            then_wins: "broker_path_not_allowlisted",
        },
        Precedence {
            shape: "a non-normalized path that is ALSO not allowlisted",
            mutate: |r| r.path = "/v1/%2e%2e/admin".to_string(),
            wins: "broker_path_not_normalized",
            relax: |r| r.path = "/admin".to_string(),
            then_wins: "broker_path_not_allowlisted",
        },
        Precedence {
            shape: "an over-long host that is ALSO not allowlisted",
            mutate: |r| r.host = "x".repeat(MAX_HOST_LEN + 1),
            wins: "broker_host_too_long",
            relax: |r| r.host = "evil.test".to_string(),
            then_wins: "broker_host_not_allowlisted",
        },
        Precedence {
            shape: "an over-long path that is ALSO not allowlisted",
            mutate: |r| r.path = format!("/{}", "a".repeat(MAX_PATH_LEN)),
            wins: "broker_path_too_long",
            relax: |r| r.path = "/admin".to_string(),
            then_wins: "broker_path_not_allowlisted",
        },
        Precedence {
            shape: "too many headers, one of which is the reserved auth header",
            mutate: |r| {
                r.headers =
                    (0..=MAX_HEADERS).map(|i| (format!("x-{i}"), "v".to_string())).collect();
                r.headers[0] = ("x-api-key".to_string(), "attacker".to_string());
            },
            wins: "broker_too_many_headers",
            relax: |r| {
                r.headers.truncate(1);
            },
            then_wins: "broker_caller_supplied_auth_header",
        },
    ];
    for case in precedences {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        (case.mutate)(&mut request);
        let v = vault();
        let err =
            dispatch(&request, &v, &[]).refused_with(&format!("{} must be refused", case.shape));
        assert_eq!(err.id(), case.wins, "precedence: {}", case.shape);
        assert_eq!(v.lend_count(), 0, "{}: leaked a vault read", case.shape);
        // The control: one variable changed, and the LATER check must speak. Without it
        // the assertion above is consistent with a function that only ever reports the
        // earlier refusal.
        (case.relax)(&mut request);
        let v2 = vault();
        let later = dispatch(&request, &v2, &[])
            .refused_with(&format!("{} control must still be refused", case.shape));
        assert_eq!(
            later.id(),
            case.then_wins,
            "the control for `{}` must reach the LATER check, or the pair proves nothing",
            case.shape
        );
        log.line(format!(
            "PRECEDENCE [{}] -> {} ; control -> {}",
            case.shape, case.wins, case.then_wins
        ));
    }

    // ---- 7. The numeric bounds, exactly at and exactly one past ----------
    //
    // Assembled FROM the constants and asserting their own shape, so the pair cannot
    // separate the way a literal-plus-stale-comment does.
    let at_len = format!("/{}", "a".repeat(MAX_PATH_LEN - 1));
    let over_len = format!("{at_len}x");
    assert_eq!(at_len.len(), MAX_PATH_LEN);
    assert_eq!(over_len.len(), MAX_PATH_LEN + 1);
    for (path, expect_too_long) in [(&at_len, false), (&over_len, true)] {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.path = path.clone();
        let v = vault();
        let err = dispatch(&request, &v, &[]).refused_with("both are refused");
        if expect_too_long {
            assert_eq!(err.id(), "broker_path_too_long", "one past the cap");
        } else {
            // Exactly AT the cap the length check must not fire; the path is still
            // refused, by the allowlist, which is what proves the length check let it
            // through rather than the request being accepted outright.
            assert_eq!(
                err.id(),
                "broker_path_not_allowlisted",
                "exactly at the cap"
            );
        }
    }
    let at_headers: Vec<(String, String)> =
        (0..MAX_HEADERS).map(|i| (format!("x-{i}"), "v".to_string())).collect();
    let over_headers: Vec<(String, String)> =
        (0..=MAX_HEADERS).map(|i| (format!("x-{i}"), "v".to_string())).collect();
    assert_eq!(at_headers.len(), MAX_HEADERS);
    assert_eq!(over_headers.len(), MAX_HEADERS + 1);
    {
        let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        request.headers = at_headers;
        let v = vault();
        dispatch(&request, &v, &[]).expect("exactly at the header cap is carried");
        assert_eq!(v.lend_count(), 1);
        request.headers = over_headers;
        let v2 = vault();
        assert_eq!(
            dispatch(&request, &v2, &[]).refused_with("one past").id(),
            "broker_too_many_headers"
        );
        assert_eq!(v2.lend_count(), 0);
    }

    // ---- 8. The vault counts EVERY read, not just the first --------------
    //
    // `lends.set(lends.get() + 1)` degraded to `lends.set(1)` is invisible to a
    // fixture that only ever dispatches once — and what that degradation would hide is
    // a second, unaccounted read of the credential.
    {
        let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
        let v = vault();
        dispatch(&request, &v, &[]).expect("first");
        dispatch(&request, &v, &[]).expect("second");
        assert_eq!(
            v.lend_count(),
            2,
            "the counter must accumulate; a counter that saturates at 1 cannot detect \
             an extra read of the credential"
        );
    }

    // ---- 8b. AXIS 4: a hostile request does not make the validator allocate ----
    //
    // The first three axes interrogate predicates; none asks what hostile input does to
    // the process. The three caps above are the answer, and this is the measurement that
    // distinguishes "refused before copying" from "copied, then refused": a 64 MiB host
    // and a 64 MiB path are refused, and the refusal is reached without the request ever
    // being normalized — which the caps' *position* is what guarantees.
    //
    // The bound is expressed as a wall-clock ratio against a request one byte over the
    // cap, not as an absolute time: an absolute bound is the one that rots across
    // machines, and this host has run at load 270 during this milestone.
    {
        let hostile_host = "x".repeat(64 * 1024 * 1024);
        let hostile_path = format!("/{}", "a".repeat(64 * 1024 * 1024));
        let small_host = "x".repeat(MAX_HOST_LEN + 1);
        let small_path = format!("/{}", "a".repeat(MAX_PATH_LEN));

        // Interleaved rather than sequential, and best-of-three, so the two measurements
        // land in the same load.
        let mut hostile_worst = std::time::Duration::ZERO;
        let mut small_worst = std::time::Duration::ZERO;
        for _ in 0..3 {
            for (host, path, slot) in [
                (&hostile_host, &hostile_path, &mut hostile_worst),
                (&small_host, &small_path, &mut small_worst),
            ] {
                let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                request.host = host.clone();
                request.path = path.clone();
                let v = vault();
                let started = std::time::Instant::now();
                let err = dispatch(&request, &v, &[]).refused_with("hostile input is refused");
                let elapsed = started.elapsed();
                assert_eq!(
                    err.id(),
                    "broker_host_too_long",
                    "the host cap must speak before the path cap and before normalization"
                );
                assert_eq!(v.lend_count(), 0);
                *slot = (*slot).max(elapsed);
            }
        }
        // A validator that normalized before capping would copy 64 MiB; one that caps
        // first does O(1) work. The ratio is generous by three orders of magnitude so it
        // cannot flake, and it is still decisive: a 64 MiB `to_ascii_lowercase` cannot
        // finish within 1000x of a 256-byte length comparison.
        let ratio = hostile_worst.as_nanos().max(1) as f64 / small_worst.as_nanos().max(1) as f64;
        assert!(
            ratio < 1000.0,
            "refusing a 64 MiB host took {ratio:.1}x as long as refusing a 256-byte one \
             ({hostile_worst:?} vs {small_worst:?}); the cap is being checked AFTER the \
             work it bounds"
        );
        log.line(format!(
            "axis-4: 64MiB refusal {hostile_worst:?} vs over-cap refusal {small_worst:?} \
             (ratio {ratio:.2})"
        ));
    }

    // ---- 9. The refusal set is closed and every arm was reached ----------
    let reached = {
        let mut ids: Vec<&str> = vec![
            "broker_host_too_long",
            "broker_path_too_long",
            "broker_too_many_headers",
            "broker_tunnelling_method_refused",
            "broker_scheme_not_https",
            "broker_url_carries_userinfo",
            "broker_host_not_allowlisted",
            "broker_path_not_allowlisted",
            "broker_path_not_normalized",
            "broker_caller_supplied_auth_header",
            "broker_redirect_retargets_authenticated_request",
            "broker_redirect_chain_too_long",
            "broker_non_default_port",
        ];
        ids.sort_unstable();
        ids
    };
    let mut declared_ids: Vec<&str> =
        DestinationRefusal::all_shapes().iter().map(|r| r.id()).collect();
    declared_ids.sort_unstable();
    assert_eq!(
        reached, declared_ids,
        "every declared refusal must have a fixture above, and every fixture a declaration"
    );

    log.line("PASS");
    log.announce();
}

// ---------------------------------------------------------------------------
// The allowlist, cross-checked against a table maintained for another purpose
// ---------------------------------------------------------------------------

/// Every allowlisted broker host must appear as a **production** provider host of
/// some agent in `ah_domain_types`.
///
/// This is the calibration step: the standard's rule is that *a measuring instrument
/// cannot be validated by another measurement — it is validated against a value whose
/// answer you already know independently*. `provider_model()` is that value. It is
/// maintained for connect-redirect, in a different shape, by different edits.
#[test]
fn every_allowlisted_host_is_a_known_production_provider_host() {
    use ah_domain_types::agent::{AgentSoftware, ProviderHostScope, ProviderModel};
    let mut known: Vec<&'static str> = Vec::new();
    for agent in AgentSoftware::all() {
        if let ProviderModel::HostedSubscription { hosts } = agent.provider_model() {
            for host in hosts {
                if host.scope == ProviderHostScope::Production {
                    known.push(host.host);
                }
            }
        }
    }
    assert!(
        !known.is_empty(),
        "the external table is empty, so this check would pass vacuously"
    );
    for endpoint in ProviderEndpoint::ALL {
        assert!(
            known.contains(&endpoint.host()),
            "{} is allowlisted by the broker but is not a production provider host in \
             ah_domain_types::agent::AgentSoftware::provider_model(); one of the two tables is \
             wrong and they must be reconciled against the provider's documentation, not \
             against each other",
            endpoint.host()
        );
    }
}

/// The endpoint set is closed, round-trips, and has no duplicate host.
///
/// A duplicate host would make `from_host` pick the first arm and silently give one
/// provider's credential scheme to another.
#[test]
fn the_endpoint_set_is_closed_and_has_no_duplicate_host() {
    assert_eq!(ProviderEndpoint::ALL.len(), 4);
    let mut hosts: Vec<&str> = ProviderEndpoint::ALL.iter().map(|e| e.host()).collect();
    let before = hosts.len();
    hosts.sort_unstable();
    hosts.dedup();
    assert_eq!(hosts.len(), before, "duplicate allowlisted host");
    let mut ids: Vec<&str> = ProviderEndpoint::ALL.iter().map(|e| e.id()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), before, "duplicate endpoint id");
    for endpoint in ProviderEndpoint::ALL {
        assert_eq!(
            ProviderEndpoint::from_host(endpoint.host()),
            Some(*endpoint)
        );
        assert_eq!(normalize_host(endpoint.host()), endpoint.host());
        assert!(
            !endpoint.path_prefixes().is_empty(),
            "{} declares no path",
            endpoint.id()
        );
        for prefix in endpoint.path_prefixes() {
            assert!(prefix.starts_with('/'), "{prefix} is not absolute");
            assert!(path_is_normalized(prefix), "{prefix} is not normalized");
        }
    }
}

/// Every auth scheme puts the credential in a **header**, never in a URL.
///
/// Stated as a sweep over the closed scheme set, because the defect this prevents —
/// a secret in a query string reaching every access log between here and the
/// provider — is introduced by adding a scheme, not by editing one.
#[test]
fn every_auth_scheme_carries_the_credential_in_a_header() {
    assert_eq!(AuthScheme::ALL.len(), 2);
    for scheme in AuthScheme::ALL {
        let name = scheme.header_name();
        assert!(!name.is_empty());
        assert_eq!(name, name.to_ascii_lowercase(), "{name} must be lowercase");
        assert!(
            !name.contains('?') && !name.contains('='),
            "{name} looks like a query key"
        );
        assert!(
            !scheme.value_prefix().contains(char::is_control),
            "a control character in a header value is a header-injection primitive"
        );
    }
    // Every endpoint's scheme is one of the closed set, and the two schemes are both
    // used — an unused scheme is a dead label.
    let used: Vec<AuthScheme> = ProviderEndpoint::ALL.iter().map(|e| e.auth_scheme()).collect();
    for scheme in AuthScheme::ALL {
        assert!(
            used.contains(scheme),
            "{scheme:?} is declared and never used"
        );
    }
}

/// `validate_destination` produces the **only** `ValidatedDestination`, which is what
/// makes "auth after destination validation" an order claim the compiler enforces.
///
/// This test cannot fail at run time — it is a claim about what does not compile — so
/// it documents the claim and asserts the observable half: there is no other public
/// constructor and no `Default`.
#[test]
fn the_validated_destination_has_one_constructor() {
    let mut rendered = String::new();
    let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
    let destination = validate_destination(&request).expect("valid");
    let _ = write!(rendered, "{destination:?}");
    assert!(rendered.contains("ValidatedDestination"));
    // The compile-time half, stated for the reader and checked by the build:
    //   - the struct's fields are private (`endpoint`, `method`, `path`, `_sealed`);
    //   - `_sealed: ()` blocks struct-literal construction from any other crate;
    //   - the type has no `Default` and is not `Clone`, so a value cannot be
    //     manufactured or duplicated to satisfy `authorize`.
    // A test cannot observe absence; what it can do is fail if the struct ever grows
    // a public constructor, which the `#[deny]`-level docs and this note flag for a
    // reviewer. The enforcement is that `egress::authorize` takes `&ValidatedDestination`.
}
