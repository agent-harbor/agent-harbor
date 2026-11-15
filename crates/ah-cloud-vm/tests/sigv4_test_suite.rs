// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP9: the AWS adapter's SigV4 signer against AWS's published known-answer
//! vectors (`third_party/aws-sig-v4-test-suite/v4/`, Apache-2.0, copied from
//! awslabs/aws-c-auth; provenance in that directory's README).
//!
//! No mocks: the vectors are AWS's own expected canonical requests, strings
//! to sign and signatures, and the signer under test is the production one
//! (`ah_cloud_vm::sigv4::sign`, which `AwsEc2Orchestrator` calls for every
//! EC2 request).
//!
//! Vacuity guard: every vector directory must hold all of its expected files,
//! non-empty; the number of directories, of vectors run and of
//! session-token vectors run are asserted, so an empty or half-copied suite
//! cannot pass.
//!
//! Falsifying mutation (performed by hand during NSP9): adding the
//! `X-Amz-Security-Token` header after signing instead of before (leaving it
//! out of `SignedHeaders`) turns `get-vanilla-with-session-token` and
//! `post-sts-header-before` red: canonical request, string to sign,
//! signature and `Authorization` all differ.

mod support;

use std::path::{Path, PathBuf};

use ah_cloud_vm::sigv4::{
    SessionTokenPlacement, SignableRequest, SignatureLocation, SigningCredentials, SigningParams,
    sign,
};
use support::TestLog;

/// The files every vector directory holds.
const VECTOR_FILES: &[&str] = &[
    "context.json",
    "request.txt",
    "header-canonical-request.txt",
    "header-string-to-sign.txt",
    "header-signature.txt",
    "header-signed-request.txt",
    "query-canonical-request.txt",
    "query-string-to-sign.txt",
    "query-signature.txt",
];

/// The size of the suite as vendored (aws-c-auth 5bc032df). A refresh that
/// changes it updates this number on purpose.
const EXPECTED_VECTOR_COUNT: usize = 38;

fn suite_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/aws-sig-v4-test-suite/v4")
        .canonicalize()
        .expect("vendored SigV4 test suite is present")
}

/// Parse a suite `request.txt`: request line, headers (a line starting with
/// whitespace continues the previous header's value), blank line, body.
fn parse_request(text: &str) -> SignableRequest {
    let (head, body) = match text.split_once("\n\n") {
        Some((head, body)) => (head, body),
        None => (text, ""),
    };
    let mut lines = head.lines();
    let request_line = lines.next().expect("request line");
    let (method, rest) = request_line.split_once(' ').expect("method");
    let path = rest.strip_suffix(" HTTP/1.1").expect("HTTP/1.1 request line");
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with(' ') || line.starts_with('\t') {
            let last = headers.last_mut().expect("continuation follows a header");
            last.1.push(' ');
            last.1.push_str(line.trim());
            continue;
        }
        let (name, value) = line.split_once(':').expect("header line");
        headers.push((name.to_string(), value.to_string()));
    }
    SignableRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers,
        body: body.as_bytes().to_vec(),
    }
}

fn read(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(name))
        .unwrap_or_else(|e| panic!("read {}/{name}: {e}", dir.display()))
        .trim_end_matches('\n')
        .to_string()
}

/// The `Authorization` value in a suite `header-signed-request.txt`.
fn expected_authorization(signed_request: &str) -> String {
    signed_request
        .lines()
        .find_map(|line| line.strip_prefix("Authorization:"))
        .expect("signed request carries Authorization")
        .to_string()
}

#[test]
fn test_sigv4_known_answer_vectors_with_session_token() {
    let log = TestLog::new("test_sigv4_known_answer_vectors_with_session_token");
    let dir = suite_dir();
    let mut vectors: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("list suite")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.is_dir())
        .collect();
    vectors.sort();
    log.line(format!(
        "suite {} holds {} vectors",
        dir.display(),
        vectors.len()
    ));

    // Vacuity guard: the suite is complete and non-empty.
    assert_eq!(
        vectors.len(),
        EXPECTED_VECTOR_COUNT,
        "vendored suite has an unexpected number of vectors"
    );
    for vector in &vectors {
        for file in VECTOR_FILES {
            let len = std::fs::metadata(vector.join(file))
                .unwrap_or_else(|e| panic!("{}/{file}: {e}", vector.display()))
                .len();
            assert!(len > 0, "{}/{file} is empty", vector.display());
        }
    }

    let mut ran = 0usize;
    let mut token_signed_ran = 0usize;
    let mut token_unsigned_ran = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for vector in &vectors {
        let name = vector.file_name().unwrap().to_string_lossy().to_string();
        let context: serde_json::Value =
            serde_json::from_str(&read(vector, "context.json")).expect("context.json parses");
        let creds = &context["credentials"];
        let access_key_id = creds["access_key_id"].as_str().expect("access key");
        let secret = creds["secret_access_key"].as_str().expect("secret");
        let token = creds["token"].as_str();
        let omit_token = context["omit_session_token"].as_bool().unwrap_or(false);
        let time = chrono::DateTime::parse_from_rfc3339(context["timestamp"].as_str().unwrap())
            .expect("timestamp")
            .with_timezone(&chrono::Utc);
        let request = parse_request(&std::fs::read_to_string(vector.join("request.txt")).unwrap());
        let placement = if omit_token {
            SessionTokenPlacement::AddedAfterSigning
        } else {
            SessionTokenPlacement::Signed
        };

        for (mode, location) in [
            ("header", SignatureLocation::Headers),
            (
                "query",
                SignatureLocation::QueryParams {
                    expires_in: context["expiration_in_seconds"].as_u64().unwrap_or(3600),
                },
            ),
        ] {
            let params = SigningParams {
                credentials: SigningCredentials {
                    access_key_id,
                    secret_access_key: secret,
                    session_token: token,
                },
                region: context["region"].as_str().unwrap(),
                service: context["service"].as_str().unwrap(),
                time,
                normalize_path: context["normalize"].as_bool().unwrap_or(true),
                sign_body: context["sign_body"].as_bool().unwrap_or(false),
                token_placement: placement,
                location,
            };
            let out = sign(&request, &params);
            let mut check = |what: &str, got: &str, file: &str| {
                let want = read(vector, file);
                if got != want {
                    failures.push(format!("{name} [{mode}] {what} differs"));
                    log.line(format!(
                        "FAIL {name} [{mode}] {what}\n--- want\n{want}\n--- got\n{got}"
                    ));
                }
            };
            check(
                "canonical request",
                &out.canonical_request,
                &format!("{mode}-canonical-request.txt"),
            );
            check(
                "string to sign",
                &out.string_to_sign,
                &format!("{mode}-string-to-sign.txt"),
            );
            check(
                "signature",
                &out.signature,
                &format!("{mode}-signature.txt"),
            );
            if mode == "header" {
                let want = expected_authorization(&read(vector, "header-signed-request.txt"));
                let got = out.authorization().unwrap_or_default().to_string();
                if got != want {
                    failures.push(format!("{name} [header] Authorization differs"));
                    log.line(format!(
                        "FAIL {name} Authorization\nwant {want}\ngot  {got}"
                    ));
                }
                // With a signed token, the token header must be in
                // SignedHeaders; with the legacy placement it must not be.
                if token.is_some() {
                    let signed = out.signed_headers.split(';').any(|h| h == "x-amz-security-token");
                    if signed == omit_token {
                        failures.push(format!(
                            "{name}: x-amz-security-token signed={signed}, omit={omit_token}"
                        ));
                    }
                }
            }
            ran += 1;
        }
        if token.is_some() {
            if omit_token {
                token_unsigned_ran += 1;
            } else {
                token_signed_ran += 1;
            }
        }
        log.line(format!("ran {name}"));
    }

    log.line(format!(
        "ran {ran} signings; {token_signed_ran} signed-token vectors, \
         {token_unsigned_ran} legacy unsigned-token vectors; {} failures",
        failures.len()
    ));
    // Vacuity guard: every vector ran in both modes, including the token ones.
    assert_eq!(ran, EXPECTED_VECTOR_COUNT * 2, "not every vector ran");
    assert_eq!(
        token_signed_ran, 2,
        "expected get-vanilla-with-session-token and post-sts-header-before"
    );
    assert_eq!(token_unsigned_ran, 1, "expected post-sts-header-after");
    assert!(
        failures.is_empty(),
        "{} SigV4 vector mismatches (details in {}):\n{}",
        failures.len(),
        log.path().display(),
        failures.join("\n")
    );
}
