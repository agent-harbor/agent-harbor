// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every forbidden data class is refused (`specs/Breakage-Ingestion-API.md`
//! § Privacy enforcement, § Test obligations; BI-AREQ2), milestone BI1.
//!
//! The validator is the same function at the client pre-flight and at the
//! service, so refusing here is refusing at both. The service-side
//! obligations (nothing persisted or logged) are BI2's tests.
//!
//! # Fixtures
//!
//! Invented only. Secrets are synthetic strings in the documented shapes of
//! `ah_domain_types::secret_patterns`, assembled at run time from a prefix
//! split across literals and random filler from a fixed seed, so no
//! credential-shaped literal exists in the source. Emails and hosts use
//! `example.com`, addresses the documentation range `192.0.2.0/24`
//! (RFC 5737), and bodies are invented JSON.
//!
//! # Mocks
//!
//! None. The tests call the real validator.
//!
//! The totality test uses a seeded generator in place of a fuzzing or
//! property-testing dependency, so its inputs reproduce without one.

mod common;

use ah_breakage_report::RejectionReason;
use common::{
    SplitMix64, TestLog, example_value, example_with_path, occurrences_of, validate_value,
};
use serde_json::{Value, json};

/// One forbidden-class fixture: a report carrying the class in an otherwise
/// valid position, the same report with an allowed value in that position
/// (the vacuity guard), the expected reason, and the markers that must not
/// appear in the refusal.
struct Fixture {
    label: &'static str,
    forbidden: Value,
    allowed: Value,
    reason: RejectionReason,
    markers: Vec<String>,
}

/// Random filler for synthetic tokens: letters and digits from a fixed seed.
fn filler(rng: &mut SplitMix64, len: usize) -> String {
    rng.token(
        b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789",
        len,
    )
}

/// A report whose single changed field has `path`, and its allowed twin.
fn path_fixture(
    label: &'static str,
    path: &str,
    reason: RejectionReason,
    markers: Vec<String>,
) -> Fixture {
    Fixture {
        label,
        forbidden: example_with_path(path),
        allowed: example_with_path("usage_meter.used"),
        reason,
        markers,
    }
}

fn with(mutate: impl FnOnce(&mut Value)) -> Value {
    let mut value = example_value();
    mutate(&mut value);
    value
}

fn fixtures() -> Vec<Fixture> {
    let mut rng = SplitMix64::new(0x0b1_2026_1023);

    // A synthetic Anthropic-shaped key: "sk-" + "ant-" + filler.
    let api_key_filler = filler(&mut rng, 32);
    let api_key = ["sk-", "ant-", "api03-", &api_key_filler].concat();
    // An OpenAI-shaped project key.
    let project_key_filler = filler(&mut rng, 28);
    let project_key = ["sk-", "proj-", &project_key_filler].concat();
    // A JWT-shaped string: three base64url parts, the first two starting
    // with "eyJ" (an encoded `{"`), each part a path segment.
    let jwt_header = filler(&mut rng, 14);
    let jwt_claims = filler(&mut rng, 18);
    let jwt_signature = ["s", &filler(&mut rng, 20)].concat();
    let jwt = format!("eyJ{jwt_header}.eyJ{jwt_claims}.{jwt_signature}");
    // A cookie: as the header value, and smuggled as structure.
    let cookie_value = filler(&mut rng, 24);
    let cookie_header = format!("sessionid={cookie_value}; Path=/");
    let cookie_structure = format!("cookie.v{cookie_value}");

    let unknown_value = format!("invented body {}", filler(&mut rng, 12));

    vec![
        path_fixture(
            "synthetic API key as a path",
            &api_key,
            RejectionReason::SecretDetected,
            vec![api_key_filler.clone()],
        ),
        path_fixture(
            "synthetic API key as a nested segment",
            &format!("credentials.{project_key}"),
            RejectionReason::SecretDetected,
            vec![project_key_filler.clone()],
        ),
        path_fixture(
            "JWT split across segments",
            &jwt,
            RejectionReason::SecretDetected,
            vec![jwt_header.clone(), jwt_claims.clone()],
        ),
        path_fixture(
            "cookie header value",
            &cookie_header,
            RejectionReason::InvalidCharset,
            vec![cookie_value.clone()],
        ),
        path_fixture(
            "cookie smuggled as structure",
            &cookie_structure,
            RejectionReason::ForbiddenWord,
            vec![cookie_value.clone()],
        ),
        path_fixture(
            "email split across segments",
            "someone.example.com",
            RejectionReason::HostLikePath,
            vec!["someone".into(), "example".into()],
        ),
        path_fixture(
            "email in one piece",
            "someone@example.com",
            RejectionReason::InvalidCharset,
            vec!["someone".into(), "example".into()],
        ),
        path_fixture(
            "dotted IPv4 address",
            "192.0.2.17",
            RejectionReason::InvalidFieldPath,
            vec!["192".into()],
        ),
        path_fixture(
            "IPv4 address inside an identifier",
            "peer_192_0_2_17",
            RejectionReason::DynamicSegment,
            vec!["192".into()],
        ),
        path_fixture(
            "URL with a query string",
            "https://example.com/usage?account=someone",
            RejectionReason::InvalidCharset,
            vec!["someone".into(), "example".into()],
        ),
        path_fixture(
            "HTML fragment",
            r#"<div class="usage-meter">42 of 50</div>"#,
            RejectionReason::InvalidCharset,
            vec!["usage-meter".into(), "42 of 50".into()],
        ),
        path_fixture(
            "pasted JSON body",
            r#"{"five_hour":{"utilization":42.5,"resets_at":"invented"}}"#,
            RejectionReason::InvalidCharset,
            vec!["invented".into(), "42.5".into()],
        ),
        path_fixture(
            "random token as a segment",
            &format!("limits[].{}", ["Z", &filler(&mut rng, 22)].concat()),
            RejectionReason::DynamicSegment,
            vec![],
        ),
        Fixture {
            label: "secret in a registry field",
            forbidden: with(|v| v["provider"] = json!(api_key)),
            allowed: example_value(),
            // Longer than any provider id; a shorter one fails the charset.
            reason: RejectionReason::FieldTooLong,
            markers: vec![api_key_filler.clone()],
        },
        Fixture {
            label: "email in a registry field",
            forbidden: with(|v| v["variant"] = json!("someone@example.com")),
            allowed: example_value(),
            reason: RejectionReason::InvalidCharset,
            markers: vec!["someone".into()],
        },
        Fixture {
            label: "unknown top-level field carrying a body",
            forbidden: with(|v| v["debug_body"] = json!(unknown_value)),
            allowed: example_value(),
            reason: RejectionReason::UnknownField,
            markers: vec!["debug_body".into(), unknown_value.clone()],
        },
        Fixture {
            label: "unknown nested field carrying a host name",
            forbidden: with(|v| v["client"]["hostname"] = json!("build-box.example.com")),
            allowed: example_value(),
            reason: RejectionReason::UnknownField,
            markers: vec!["hostname".into(), "build-box".into()],
        },
        Fixture {
            label: "report_id member",
            forbidden: with(|v| v["report_id"] = json!("0b1c2d3e-4f50-4617-8293-a4b5c6d7e8f9")),
            allowed: example_value(),
            reason: RejectionReason::UnknownField,
            markers: vec!["report_id".into(), "4f50".into()],
        },
        Fixture {
            label: "exact occurrences",
            forbidden: with(|v| v["occurrences"] = json!(12)),
            allowed: with(|v| v["occurrences"] = json!(10)),
            reason: RejectionReason::OccurrencesOutOfRange,
            markers: vec!["12".into()],
        },
        Fixture {
            label: "version with a four-digit component",
            forbidden: with(|v| v["client"]["app_version"] = json!("0.7.1000")),
            allowed: with(|v| v["client"]["app_version"] = json!("0.7.3")),
            reason: RejectionReason::InvalidCharset,
            markers: vec!["1000".into()],
        },
        Fixture {
            label: "commit hash as build metadata",
            forbidden: with(|v| v["client"]["app_version"] = json!("0.7.3+g1a2b3c4d")),
            allowed: example_value(),
            reason: RejectionReason::InvalidCharset,
            markers: vec!["1a2b3c4d".into()],
        },
    ]
}

#[test]
fn test_bi1_validator_refuses_each_forbidden_class() {
    let mut log = TestLog::create("test_bi1_validator_refuses_each_forbidden_class");
    for fixture in fixtures() {
        // Vacuity guard: the same report with an allowed value validates, so
        // the refusal below is caused by the forbidden value alone.
        if let Err(rejection) = validate_value(&fixture.allowed) {
            panic!(
                "{}: the allowed twin must validate, got {rejection}; see {}",
                fixture.label,
                log.location()
            );
        }
        let rejection = match validate_value(&fixture.forbidden) {
            Ok(_) => panic!("{}: accepted; see {}", fixture.label, log.location()),
            Err(rejection) => rejection,
        };
        let rendered = format!("{rejection} {rejection:?}");
        let echoes: usize =
            fixture.markers.iter().map(|marker| occurrences_of(&rendered, marker)).sum();
        // The log records the label, reason, pointer and a count only.
        log.line(format!(
            "{}: reason={} pointer={:?} marker_echoes={echoes}",
            fixture.label,
            rejection.reason(),
            rejection.pointer()
        ));
        assert_eq!(
            rejection.reason(),
            fixture.reason,
            "{}; see {}",
            fixture.label,
            log.location()
        );
        assert_eq!(
            echoes,
            0,
            "{}: the refusal contains {echoes} fixture marker(s); see {}",
            fixture.label,
            log.location()
        );
    }
}

/// Every schema member name a refusal's pointer may contain.
const POINTER_MEMBERS: &[&str] = &[
    "schema_version",
    "subsystem",
    "provider",
    "collection_path",
    "surface",
    "variant",
    "error_class",
    "changed_fields",
    "client",
    "window_start",
    "occurrences",
    "app_version",
    "component",
    "os_family",
    "component_version",
    "path",
    "expected",
    "observed",
];

/// Whether `pointer` is built only from schema member names and array
/// indexes, which is what guarantees that a refusal cannot echo client data.
fn pointer_is_schema_only(pointer: &str) -> bool {
    pointer.is_empty()
        || pointer.strip_prefix('/').is_some_and(|rest| {
            rest.split('/').all(|token| {
                POINTER_MEMBERS.contains(&token)
                    || (!token.is_empty() && token.bytes().all(|b| b.is_ascii_digit()))
            })
        })
}

/// A fuzz-style totality check: the validator never panics on arbitrary
/// input, and every refusal names only schema members and indexes. Seeded,
/// so a failure reproduces; the inputs are random bytes, byte-level
/// mutations of the canonical example, and random strings (control bytes,
/// quotes, non-ASCII included) in every string member.
#[test]
fn test_bi1_validator_is_total_and_never_echoes_on_arbitrary_input() {
    let mut log =
        TestLog::create("test_bi1_validator_is_total_and_never_echoes_on_arbitrary_input");
    let mut rng = SplitMix64::new(0xb1_f022);
    let canonical = common::SPEC_EXAMPLE_COMPACT.as_bytes();
    // Bytes that matter to JSON and to the grammars, plus raw high bytes.
    let interesting: &[u8] = b"{}[]\":,.\\-_*0123456789aZ \t\n\x00\x7f\xc3\xa9\xff";
    let string_members: &[&[&str]] = &[
        &["subsystem"],
        &["provider"],
        &["collection_path"],
        &["surface"],
        &["variant"],
        &["error_class"],
        &["window_start"],
        &["client", "app_version"],
        &["client", "component"],
        &["client", "component_version"],
        &["changed_fields", "0", "path"],
        &["changed_fields", "1", "observed"],
    ];
    let mut accepted = 0usize;
    let mut refused = 0usize;
    let mut judge = |bytes: &[u8], log: &mut TestLog| {
        match ah_breakage_report::validate_report_at(bytes, common::example_now()) {
            Ok(_) => accepted += 1,
            Err(rejection) => {
                refused += 1;
                if !pointer_is_schema_only(rejection.pointer()) {
                    // Log only the reason and the pointer's length: the
                    // pointer itself is what is suspected of echoing.
                    log.line(format!(
                        "non-schema pointer: reason={} pointer_len={}",
                        rejection.reason(),
                        rejection.pointer().len()
                    ));
                    panic!(
                        "a refusal pointer holds non-schema text; see {}",
                        log.location()
                    );
                }
            }
        }
    };

    for _ in 0..3_000 {
        let len = rng.in_range(0, 9_000);
        let bytes: Vec<u8> = (0..len).map(|_| (rng.next_u64() & 0xff) as u8).collect();
        judge(&bytes, &mut log);
    }
    for _ in 0..10_000 {
        let mut bytes = canonical.to_vec();
        for _ in 0..rng.in_range(1, 6) {
            let at = rng.in_range(0, bytes.len().saturating_sub(1));
            let byte = interesting[rng.in_range(0, interesting.len() - 1)];
            match rng.in_range(0, 2) {
                0 => bytes[at] = byte,
                1 => bytes.insert(at, byte),
                _ => {
                    bytes.remove(at);
                }
            }
        }
        judge(&bytes, &mut log);
    }
    for _ in 0..10_000 {
        let mut value = example_value();
        let target = string_members[rng.in_range(0, string_members.len() - 1)];
        let len = rng.in_range(0, 200);
        let text: String = (0..len)
            .map(|_| match rng.in_range(0, 9) {
                0 => char::from_u32(rng.in_range(0, 0x1f) as u32).unwrap_or('?'),
                1 => ['"', '\\', '/', '@', '<', '.', '[', ']'][rng.in_range(0, 7)],
                2 => char::from_u32(rng.in_range(0x80, 0x2fff) as u32).unwrap_or('?'),
                _ => char::from(BASE_PRINTABLE[rng.in_range(0, BASE_PRINTABLE.len() - 1)]),
            })
            .collect();
        let mut slot = &mut value;
        for key in target {
            slot = match key.parse::<usize>() {
                Ok(index) => &mut slot[index],
                Err(_) => &mut slot[*key],
            };
        }
        *slot = json!(text);
        judge(&common::bytes_of(&value), &mut log);
    }
    log.line(format!("accepted {accepted}, refused {refused}"));
    assert!(
        refused > 20_000,
        "the corpus is mostly refusals; see {}",
        log.location()
    );
}

/// Printable ASCII for the random strings above.
const BASE_PRINTABLE: &[u8] =
    b" !#$%&'()*+,-.0123456789:;=>?ABCDEFGHIJKLMNOPQRSTUVWXYZ^_`abcdefghijklmnopqrstuvwxyz{|}~";
