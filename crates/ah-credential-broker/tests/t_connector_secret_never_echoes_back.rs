// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Issue **#393**, the response half: whatever an upstream sends back, the
//! secret its request was given is not in the answer the sandbox receives.
//!
//! # The defect this pins
//!
//! The connector broker substituted the real secret into the request and then
//! returned the upstream's response headers and body **verbatim**. An API that
//! reflects its request (an echo endpoint, an error that quotes the token it
//! rejected, a `Location` that carries it, a debug field) therefore handed the
//! raw credential to the sandbox. Binding the placeholder to its auth header
//! (`t_connector_placeholder_is_bound_to_its_auth_header`) narrows what the
//! sandbox can make the upstream see; it cannot stop an upstream from echoing
//! the auth header itself, so every answer to a request that carried a secret
//! goes through a [`ResponseRedactor`].
//!
//! # The fake echoing vendor
//!
//! [`echo_vendor`] stands in for the upstream: it reads the `authorization`
//! value the broker would put on the wire and answers with it in every form an
//! API has been seen to use, all at once: raw, upper-cased, JSON-escaped
//! (PHP-style `\/`), percent-encoded (both hex cases, and form-encoded), base64
//! and base64url, the three HTTP Basic shapes that put the secret at each of
//! the three base64 alignments, hex, and `\u00XX` escapes. The test oracle
//! re-derives every form independently of the library ([`b64`], [`percent`],
//! checked against the RFC 4648 §10 vectors) and asserts none survives, that
//! the echo was *replaced* by the placeholder rather than dropped, and that the
//! bytes around it are unchanged (the control).
//!
//! Every secret here is a labelled dummy.

// The library is `#![cfg(unix)]`.
#![cfg(unix)]

mod support;

use ah_credential_broker::destination::{ConnectorEgressPolicy, ObservedEgress};
use ah_credential_broker::redaction::{RedactedResponse, ResponseRefusal};
use ah_credential_broker::relay::{
    ConnectorRelay, EgressRequest, OAuthTokenService, PersistError, PersistRequest, RefreshRequest,
    RefreshedTokens, SubstitutedRequest, SubstitutionRefusal, TokenRefreshError,
};

/// The dummy secret. It carries every byte class that makes an encoding differ
/// from the raw text: `/`, `+` and `=` (base64's own alphabet and padding, and
/// reserved in a URL), `~` and `.` (unreserved), `_` and `-` (the base64url
/// alphabet), both letter cases and digits. The closing `???` makes its base64
/// and base64url differ at every alignment (sextets 62 and 63), so a scanner
/// that knew only one alphabet would miss a form the vendor echoes;
/// [`connector_echo_oracle_encoders_match_rfc_4648_section_10`] asserts it.
const SECRET: &str = "sk_live~DUMMY.393/echo+Token=Zz-0123456789_abcdef???";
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

fn bind(policy: ConnectorEgressPolicy, secret: &str) -> (ConnectorRelay, String) {
    let mut relay = ConnectorRelay::new();
    let reference = relay
        .register_static(CREDENTIAL, policy, secret.to_string())
        .expect("binding registers");
    (relay, reference.placeholder())
}

fn default_policy() -> ConnectorEgressPolicy {
    ConnectorEgressPolicy::new(SERVICE, &[HOST.to_string()], &[]).expect("policy builds")
}

fn send(
    relay: &mut ConnectorRelay,
    headers: &[(String, String)],
) -> Result<SubstitutedRequest, SubstitutionRefusal> {
    let observed = ObservedEgress::to(HOST);
    relay.substitute(
        &EgressRequest {
            observed: &observed,
            target: "/v1/echo",
            headers,
            body: b"{}",
        },
        &NoRefresh,
        1_000_000,
    )
}

fn header(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

// ---------------------------------------------------------------------------
// The oracle's own encoders: written here, not borrowed from the library, so a
// defect in the library's encoder cannot hide the same defect in the check.
// ---------------------------------------------------------------------------

/// Base64 (RFC 4648 §4), or base64url (§5), with or without padding.
fn b64(bytes: &[u8], url: bool, pad: bool) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let alphabet = if url { URL } else { STD };
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(
                    alphabet[((word >> (18 - 6 * index)) & 63) as usize],
                ));
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// Percent-encoding (RFC 3986 §2.1) of everything but the unreserved set, with
/// upper- or lower-case hex.
fn percent(text: &str, upper: bool) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else if upper {
                format!("%{byte:02X}")
            } else {
                format!("%{byte:02x}")
            }
        })
        .collect()
}

/// `application/x-www-form-urlencoded`: percent-encodes `~` too.
fn form_encoded(text: &str) -> String {
    percent(text, true).replace('~', "%7E")
}

/// JSON string escaping the way PHP's `json_encode` does it (`/` as `\/`).
fn json_escaped(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('/', "\\/")
}

/// Every byte as a JSON `\u00XX` escape.
fn unicode_escaped(text: &str) -> String {
    text.bytes().map(|byte| format!("\\u{byte:04x}")).collect()
}

fn hex(text: &str, upper: bool) -> String {
    text.bytes()
        .map(|byte| {
            if upper {
                format!("{byte:02X}")
            } else {
                format!("{byte:02x}")
            }
        })
        .collect()
}

/// The characters of `base64(prefix ++ secret ++ suffix)` that are fully
/// determined by the secret: what survives of it whatever surrounds it.
fn base64_core(prefix: &str, secret: &str, suffix: &str, url: bool) -> String {
    let blob = b64(format!("{prefix}{secret}{suffix}").as_bytes(), url, true);
    let start_bits = prefix.len() * 8;
    let end_bits = (prefix.len() + secret.len()) * 8;
    blob[start_bits.div_ceil(6)..end_bits / 6].to_string()
}

#[test]
fn connector_echo_oracle_encoders_match_rfc_4648_section_10() {
    let vectors = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];
    for (input, expected) in vectors {
        assert_eq!(b64(input.as_bytes(), false, true), expected, "{input:?}");
    }
    assert_eq!(b64(&[0xfb, 0xff], true, false), "-_8");
    assert_eq!(b64(&[0xfb, 0xff], false, true), "+/8=");
    assert_eq!(percent("a/b+c=d~e", true), "a%2Fb%2Bc%3Dd~e");
    // The secret exercises both base64 alphabets at every alignment the vendor
    // echoes base64url in (see `SECRET`); otherwise the two encodings would be
    // the same text and the echo test could not tell them apart.
    for prefix in ["", "user:"] {
        assert_ne!(
            base64_core(prefix, SECRET, "", true),
            base64_core(prefix, SECRET, "", false),
            "base64url and base64 of the secret after {prefix:?} must differ"
        );
    }
}

// ---------------------------------------------------------------------------
// The fake echoing vendor
// ---------------------------------------------------------------------------

/// The three HTTP Basic shapes (RFC 7617 §2), one per base64 alignment of the
/// secret inside the blob: prefix length 0, 4 and 5 bytes.
const BASIC_SHAPES: [(&str, &str); 3] = [("", ":"), ("api:", ""), ("user:", "")];

/// The upstream: answers with the credential it was sent, in every form.
fn echo_vendor(wire: &[(&str, &str)]) -> (Vec<(String, Vec<u8>)>, Vec<u8>) {
    let auth = wire
        .iter()
        .find(|(name, _)| *name == "authorization")
        .map(|(_, value)| *value)
        .expect("the request reached the vendor with its auth header");
    let token = auth.strip_prefix("Bearer ").expect("a bearer credential");
    let headers: Vec<(String, Vec<u8>)> = vec![
        ("content-type".into(), b"application/json".to_vec()),
        ("x-echo-authorization".into(), auth.as_bytes().to_vec()),
        (
            "x-echo-upper".into(),
            auth.to_ascii_uppercase().into_bytes(),
        ),
        (
            "location".into(),
            format!("https://{HOST}/v1/next?token={}", percent(token, true)).into_bytes(),
        ),
        (
            "set-cookie".into(),
            format!(
                "echo={}; Path=/; Secure",
                b64(token.as_bytes(), false, true)
            )
            .into_bytes(),
        ),
        (
            "www-authenticate".into(),
            format!(
                "Basic realm=\"echo\", error=\"invalid_token\", basic=\"{}\"",
                b64(format!("user:{token}").as_bytes(), false, true)
            )
            .into_bytes(),
        ),
        ("x-request-id".into(), b"req_8f14e45f".to_vec()),
    ];
    let basics: Vec<String> = BASIC_SHAPES
        .iter()
        .map(|(prefix, suffix)| b64(format!("{prefix}{token}{suffix}").as_bytes(), false, true))
        .collect();
    let body = format!(
        "{{\"headers\":{{\"Authorization\":\"{auth_json}\"}},\
         \"args\":{{\"token\":\"{pct_lower}\"}},\
         \"form\":\"token={form}\",\
         \"b64\":\"{b64_std}\",\
         \"b64url\":\"{b64_url}\",\
         \"basic_secret_as_user\":\"{basic0}\",\
         \"basic_after_api\":\"{basic1}\",\
         \"basic_after_user\":\"{basic2}\",\
         \"basic_url_after_user\":\"{basic_url}\",\
         \"hex\":\"{hex_upper}\",\
         \"unicode\":\"{unicode}\",\
         \"origin\":\"203.0.113.7\"}}",
        auth_json = json_escaped(auth),
        pct_lower = percent(token, false),
        form = form_encoded(token),
        b64_std = b64(token.as_bytes(), false, true),
        b64_url = b64(token.as_bytes(), true, false),
        basic0 = basics[0],
        basic1 = basics[1],
        basic2 = basics[2],
        basic_url = b64(format!("user:{token}").as_bytes(), true, false),
        hex_upper = hex(token, true),
        unicode = unicode_escaped(token),
    );
    (headers, body.into_bytes())
}

/// Every form of `secret` the vendor used, as the oracle derives it.
fn forms_of(secret: &str) -> Vec<(&'static str, String)> {
    let mut forms = vec![
        ("raw", secret.to_string()),
        ("upper", secret.to_ascii_uppercase()),
        ("json", json_escaped(secret)),
        ("percent-upper", percent(secret, true)),
        ("percent-lower", percent(secret, false)),
        ("form", form_encoded(secret)),
        ("hex", hex(secret, true)),
        ("unicode", unicode_escaped(secret)),
        ("base64", b64(secret.as_bytes(), false, true)),
        ("base64url", b64(secret.as_bytes(), true, false)),
        (
            "base64url core after user:",
            base64_core("user:", secret, "", true),
        ),
    ];
    for (prefix, suffix) in BASIC_SHAPES {
        forms.push((
            "base64 core at an alignment",
            base64_core(prefix, secret, suffix, false),
        ));
    }
    forms
}

/// The whole answer as one text, header names included.
fn answer_text(answer: &RedactedResponse) -> String {
    let mut text = String::new();
    for (name, value) in answer.headers() {
        text.push_str(name);
        text.push_str(": ");
        text.push_str(&String::from_utf8_lossy(value));
        text.push('\n');
    }
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(answer.body()));
    text
}

fn header_value<'a>(answer: &'a RedactedResponse, name: &str) -> Option<&'a [u8]> {
    answer
        .headers()
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, value)| value.as_slice())
}

fn wire_of(served: &SubstitutedRequest) -> Vec<(&str, &str)> {
    served.headers().collect()
}

#[test]
fn connector_echoing_vendor_cannot_hand_the_secret_back_in_any_form() {
    let mut log = support::TestLog::new("t_connector_secret_never_echoes_back");
    let (mut relay, placeholder) = bind(default_policy(), SECRET);
    let served = send(
        &mut relay,
        &[
            header("Accept", "application/json"),
            header("Authorization", &format!("Bearer {placeholder}")),
        ],
    )
    .expect("the bound auth header is served");
    let redactor = served.response_redactor();
    let (headers, body) = echo_vendor(&wire_of(&served));
    drop(served);

    // The vendor really did echo the secret: otherwise the assertions below
    // would pass for the wrong reason.
    let echoed = String::from_utf8_lossy(&body);
    for (form, text) in forms_of(SECRET) {
        let in_headers = headers
            .iter()
            .any(|(_, value)| value.windows(text.len()).any(|w| w == text.as_bytes()));
        assert!(
            echoed.contains(&text) || in_headers,
            "the fake vendor does not echo the {form} form; fix the fixture"
        );
    }

    let answer = redactor
        .redact_response(
            headers.iter().map(|(n, v)| (n.as_str(), v.as_slice())),
            &body,
        )
        .expect("an identity-encoded answer is scanned");
    let text = answer_text(&answer);
    log.line(format!("redactions: {}", answer.redactions()));
    log.line(&text);

    for (form, encoded) in forms_of(SECRET) {
        if text.contains(&encoded) {
            log.announce();
            panic!("the {form} form of the secret survived redaction");
        }
    }
    let folded = text.to_ascii_lowercase();
    assert!(
        !folded.contains(&SECRET.to_ascii_lowercase()),
        "the secret survived in some letter case"
    );
    assert!(
        !folded.contains(&hex(SECRET, false)),
        "the hex form survived in some letter case"
    );
    // The echo was replaced by what the sandbox sent, not silently dropped.
    assert!(
        text.contains(&placeholder),
        "the echo should read back as the placeholder"
    );
    assert!(answer.redactions() >= forms_of(SECRET).len());
    // The control: what is not the secret is untouched, byte for byte.
    assert_eq!(
        header_value(&answer, "content-type"),
        Some(b"application/json".as_slice())
    );
    assert_eq!(
        header_value(&answer, "x-request-id"),
        Some(b"req_8f14e45f".as_slice())
    );
    assert_eq!(
        header_value(&answer, "x-echo-authorization"),
        Some(format!("Bearer {placeholder}").as_bytes())
    );
    assert!(text.contains("\"origin\":\"203.0.113.7\""));
    assert!(text.starts_with("content-type: application/json\n"));
}

#[test]
fn connector_answer_header_whose_name_carries_the_secret_is_dropped() {
    // A header name is a token (RFC 9110 §5.6.2), so this secret uses token
    // characters only.
    const NAMEABLE: &str = "skDUMMY393nameable0123456789abcdef";
    let (mut relay, placeholder) = bind(default_policy(), NAMEABLE);
    let served = send(
        &mut relay,
        &[header("Authorization", &format!("Bearer {placeholder}"))],
    )
    .expect("served");
    let redactor = served.response_redactor();
    let name = format!("x-reflected-{NAMEABLE}");
    let headers: Vec<(&str, &[u8])> = vec![
        (name.as_str(), b"1".as_slice()),
        ("x-request-id", b"req_1".as_slice()),
    ];
    let answer = redactor.redact_response(headers, b"").expect("scanned");
    assert_eq!(
        answer.headers(),
        [("x-request-id".to_string(), b"req_1".to_vec())],
        "the header naming the secret is dropped, the others kept"
    );
    assert_eq!(answer.redactions(), 1);
}

#[test]
fn connector_compressed_answer_is_refused_rather_than_passed_unscanned() {
    let (mut relay, placeholder) = bind(default_policy(), SECRET);
    let served = send(
        &mut relay,
        &[header("Authorization", &format!("Bearer {placeholder}"))],
    )
    .expect("served");
    let redactor = served.response_redactor();
    for encoding in [
        "gzip",
        "br",
        "deflate",
        "zstd",
        "identity, gzip",
        "x-custom",
    ] {
        let refused = redactor
            .redact_response(
                [("content-encoding", encoding.as_bytes())],
                b"\x1f\x8b compressed",
            )
            .expect_err(encoding);
        assert_eq!(
            refused.id(),
            "connector_response_encoded_body",
            "{encoding}"
        );
        assert!(matches!(refused, ResponseRefusal::EncodedBody { .. }));
        assert!(!refused.to_string().contains(SECRET));
    }
    // The controls: identity is scanned, and a body-less answer (HEAD, 304)
    // has nothing to hide whatever its encoding says.
    for (encoding, body) in [("identity", b"ok".as_slice()), ("gzip", b"".as_slice())] {
        let answer = redactor
            .redact_response([("Content-Encoding", encoding.as_bytes())], body)
            .expect(encoding);
        assert_eq!(answer.body(), body);
    }
}

#[test]
fn connector_request_that_carried_no_secret_gets_its_answer_untouched() {
    let (mut relay, _placeholder) = bind(default_policy(), SECRET);
    let served = send(
        &mut relay,
        &[header("Authorization", "Bearer user-supplied")],
    )
    .expect("passed through");
    let redactor = served.response_redactor();
    assert!(redactor.is_empty());
    let answer = redactor
        .redact_response([("content-encoding", b"gzip".as_slice())], b"\x1f\x8b")
        .expect("nothing to scan for");
    assert_eq!(answer.body(), b"\x1f\x8b");
    assert_eq!(answer.redactions(), 0);
}

#[test]
fn connector_vendor_header_binding_moves_the_credential_out_of_authorization() {
    let policy = default_policy().with_auth_header("X-Api-Key").expect("a token name binds");
    assert_eq!(policy.auth_header(), "x-api-key");
    let (mut relay, placeholder) = bind(policy, SECRET);

    // The vendor's header carries it, in any letter case.
    let served = send(&mut relay, &[header("X-API-KEY", &placeholder)]).expect("served");
    assert_eq!(wire_of(&served), vec![("x-api-key", SECRET)]);
    assert_eq!(served.injected_header_names(), vec!["x-api-key"]);
    // `Authorization` is now just another header it may not be put in.
    let refused = send(
        &mut relay,
        &[header("Authorization", &format!("Bearer {placeholder}"))],
    )
    .map(|served| served.injected_header_names().len());
    assert_eq!(
        refused.as_ref().err().map(SubstitutionRefusal::id),
        Some("broker_ref_outside_auth_header")
    );
    assert_eq!(relay.lend_count(), 1);

    // Narrowing the hosts keeps the binding.
    let narrowed = default_policy()
        .with_auth_header("x-api-key")
        .and_then(|policy| policy.intersect_hosts(&[HOST.to_string()]))
        .expect("intersects");
    assert_eq!(narrowed.auth_header(), "x-api-key");
}

#[test]
fn connector_auth_header_binding_must_name_a_plain_request_header() {
    let too_long = format!("x-{}", "k".repeat(64));
    for bad in [
        "",
        " ",
        "x api key",
        "x-api-key:",
        "x-api-kéy",
        "host",
        "Host",
        "content-length",
        "transfer-encoding",
        "connection",
        "proxy-authorization",
        "te",
        "upgrade",
        "ah-broker-target-host",
        "x-ah_broker_ref",
        too_long.as_str(),
    ] {
        let refused = default_policy().with_auth_header(bad).expect_err(bad);
        assert_eq!(
            refused.id(),
            "connector_policy_invalid_auth_header",
            "{bad:?}"
        );
    }
    for good in [
        "authorization",
        "x-api-key",
        "X-Shopify-Access-Token",
        "api_key",
    ] {
        assert_eq!(
            default_policy().with_auth_header(good).expect(good).auth_header(),
            good.to_ascii_lowercase()
        );
    }
    assert_eq!(default_policy().auth_header(), "authorization");
}
