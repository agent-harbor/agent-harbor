// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the IAM Roles Anywhere `CreateSession` exchange signs with an **RSA**
//! certificate key (`AWS4-X509-RSA-SHA256`), as well as with the ECDSA P-256
//! key the resolver test uses. The signing algorithm is picked from the key
//! type, so the RSA branch is code the ECDSA test never reaches.
//! `specs/Cloud-VM-AWS-Account-Contract.md` (Roles Anywhere source);
//! signing process:
//! <https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-sign-process.html>.
//!
//! The certificate and its 2048-bit RSA key are generated here, for real
//! (`rsa` for the key, `rcgen` for the self-signed certificate), and loaded
//! through the production `X509Identity::from_pem` in both encodings a team
//! may hold: PKCS#8 (`PRIVATE KEY`) and PKCS#1 (`RSA PRIVATE KEY`).
//!
//! Mocks (`allowed_mocks`): AWS has no local mode for Roles Anywhere, so the
//! service is a recording local HTTP endpoint (`ah_cloud_vm::mock_http`). It
//! is as strict as the service: it recomputes the string to sign from the
//! bytes it received and verifies the RSA PKCS#1 v1.5 / SHA-256 signature
//! against the public key of the certificate it was given, refusing (`403`)
//! anything that does not verify. The request leaves the production code over
//! a real TCP connection (`create_session`).
//!
//! Vacuity guard: the endpoint refuses a request signed with a *different*
//! RSA key and one whose body was altered after signing, so a pass is not an
//! endpoint that accepts everything. Negative control: an ECDSA identity's
//! request names the ECDSA algorithm and is refused by this RSA-only endpoint,
//! which shows the algorithm really follows the key. Falsifying mutation
//! (performed by hand, recorded in the milestone file): signing the RSA branch
//! with the wrong padding or digest in `aws_roles_anywhere.rs` turns the
//! verification red.

mod support;

use std::sync::{Arc, Mutex};

use ah_cloud_vm::aws_provisioner::Secret;
use ah_cloud_vm::aws_roles_anywhere::{
    CreateSessionRequest, X509Identity, create_session, sign_create_session,
};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use base64::Engine as _;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use rsa::pkcs1::EncodeRsaPrivateKey;
use rsa::pkcs8::EncodePrivateKey;
use sha2::{Digest, Sha256};
use support::TestLog;

const TRUST_ANCHOR: &str = "arn:aws:rolesanywhere:us-east-1:123456789012:trust-anchor/ta-rsa";
const PROFILE: &str = "arn:aws:rolesanywhere:us-east-1:123456789012:profile/pr-rsa";
const ROLE: &str = "arn:aws:iam::123456789012:role/ah-roles-anywhere-entry";
const SERIAL: u64 = 31_337;

/// A real RSA key pair and a self-signed certificate for it.
struct RsaMaterial {
    certificate_pem: String,
    pkcs8_pem: String,
    pkcs1_pem: String,
    /// The `RSAPublicKey` DER the certificate carries.
    public_key: Vec<u8>,
}

fn rsa_material() -> RsaMaterial {
    let private = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).expect("generate RSA key");
    let pkcs8_pem = private.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let pkcs1_pem = private.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let key_pair = rcgen::KeyPair::from_pem(&pkcs8_pem).expect("rcgen loads the RSA key");
    let mut params = rcgen::CertificateParams::new(vec!["rsa.ah.test".to_string()]).unwrap();
    params.serial_number = Some(rcgen::SerialNumber::from(SERIAL));
    let cert = params.self_signed(&key_pair).expect("self-sign with RSA");
    RsaMaterial {
        certificate_pem: cert.pem(),
        pkcs8_pem,
        pkcs1_pem,
        public_key: key_pair.public_key_raw().to_vec(),
    }
}

/// Verify one `CreateSession` request as the service does, RSA only.
fn verify_rsa_request(req: &CapturedRequest, public_key: &[u8]) -> Result<(), String> {
    let auth = req.headers.get("authorization").ok_or("no Authorization")?;
    let (algorithm, rest) = auth.split_once(' ').ok_or("malformed Authorization")?;
    if algorithm != "AWS4-X509-RSA-SHA256" {
        return Err(format!("unexpected algorithm {algorithm}"));
    }
    let field = |name: &str| {
        rest.split(", ")
            .find_map(|p| p.strip_prefix(&format!("{name}=")))
            .map(str::to_string)
            .ok_or_else(|| format!("no {name}"))
    };
    let credential = field("Credential")?;
    let mut parts = credential.split('/');
    if parts.next() != Some(&SERIAL.to_string()) {
        return Err(format!("the serial in {credential} is not {SERIAL}"));
    }
    let (date, region, service, term) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    if service != "rolesanywhere" || term != "aws4_request" {
        return Err(format!("bad credential scope {credential}"));
    }
    let signed_headers = field("SignedHeaders")?;
    if signed_headers != "content-type;host;x-amz-date;x-amz-x509" {
        return Err(format!("unexpected SignedHeaders {signed_headers}"));
    }
    let amz_date = req.headers.get("x-amz-date").ok_or("no X-Amz-Date")?;
    let x509 = req.headers.get("x-amz-x509").ok_or("no X-Amz-X509")?;
    base64::engine::general_purpose::STANDARD
        .decode(x509)
        .map_err(|_| "X-Amz-X509 is not base64")?;
    let canonical = format!(
        "POST\n/sessions\n\ncontent-type:{}\nhost:{}\nx-amz-date:{amz_date}\nx-amz-x509:{x509}\n\n{signed_headers}\n{}",
        req.headers.get("content-type").cloned().unwrap_or_default(),
        req.headers.get("host").cloned().unwrap_or_default(),
        hex::encode(Sha256::digest(&req.body))
    );
    let string_to_sign = format!(
        "{algorithm}\n{amz_date}\n{date}/{region}/{service}/{term}\n{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let signature = hex::decode(field("Signature")?).map_err(|_| "the signature is not hex")?;
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public_key)
        .verify(string_to_sign.as_bytes(), &signature)
        .map_err(|_| "the X.509 RSA signature does not verify".to_string())
}

struct Endpoint {
    server: MockServer,
    accepted: Arc<Mutex<u32>>,
}

fn start_endpoint(public_key: Vec<u8>) -> Endpoint {
    let server = MockServer::start();
    let accepted = Arc::new(Mutex::new(0));
    let counter = accepted.clone();
    server.route(
        Method::Post,
        "/sessions",
        move |req: &CapturedRequest| match verify_rsa_request(req, &public_key) {
            Err(e) => CannedResponse {
                status: 403,
                body: serde_json::json!({"message": e}).to_string(),
                content_type: "application/json",
            },
            Ok(()) => {
                *counter.lock().unwrap() += 1;
                CannedResponse::ok_json(serde_json::json!({
                    "credentialSet": [{
                        "credentials": {
                            "accessKeyId": "ASIARSASESSION00001",
                            "secretAccessKey": "rsa-session-secret-0000000000000000",
                            "sessionToken": "rsa-session-token",
                            "expiration": (chrono::Utc::now() + chrono::Duration::hours(1))
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                        },
                        "roleArn": ROLE,
                    }],
                }))
            }
        },
    );
    Endpoint { server, accepted }
}

fn request<'a>(endpoint: &'a str) -> CreateSessionRequest<'a> {
    CreateSessionRequest {
        endpoint,
        region: "us-east-1",
        trust_anchor_arn: TRUST_ANCHOR,
        profile_arn: PROFILE,
        role_arn: ROLE,
        duration_seconds: 3600,
    }
}

#[test]
fn aws_roles_anywhere_signs_with_an_rsa_certificate() {
    let log = TestLog::new("aws_roles_anywhere_signs_with_an_rsa_certificate");
    let material = rsa_material();
    let endpoint = start_endpoint(material.public_key.clone());

    // ---- Both key encodings sign with the RSA algorithm and verify at the endpoint. ----
    for (label, key_pem) in [
        ("PKCS#8", &material.pkcs8_pem),
        ("PKCS#1", &material.pkcs1_pem),
    ] {
        let identity = X509Identity::from_pem(&material.certificate_pem, &Secret::new(key_pem))
            .unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(identity.serial(), SERIAL.to_string());
        let before = *endpoint.accepted.lock().unwrap();
        let session = create_session(&identity, &request(&endpoint.server.base_url))
            .unwrap_or_else(|e| panic!("{label}: the endpoint refused the RSA signature: {e}"));
        assert_eq!(session.access_key_id, "ASIARSASESSION00001");
        assert_eq!(
            *endpoint.accepted.lock().unwrap(),
            before + 1,
            "{label}: the endpoint verified one RSA signature"
        );
        let signed = sign_create_session(
            &identity,
            &request(&endpoint.server.base_url),
            chrono::Utc::now(),
        )
        .unwrap();
        assert!(
            signed.authorization.starts_with("AWS4-X509-RSA-SHA256 "),
            "{label}: {}",
            signed.authorization
        );
        log.line(format!("{label}: ok"));
    }

    // ---- Vacuity guard: the endpoint is not a rubber stamp. ----
    {
        // A request signed by a different RSA key (same certificate in the header).
        let other = rsa_material();
        let impostor =
            X509Identity::from_pem(&material.certificate_pem, &Secret::new(&other.pkcs8_pem))
                .unwrap();
        let err = create_session(&impostor, &request(&endpoint.server.base_url))
            .err()
            .expect("a signature from another key is refused");
        assert!(err.to_string().contains("403"), "{err}");

        // A request whose body changed after signing.
        let identity =
            X509Identity::from_pem(&material.certificate_pem, &Secret::new(&material.pkcs8_pem))
                .unwrap();
        let signed = sign_create_session(
            &identity,
            &request(&endpoint.server.base_url),
            chrono::Utc::now(),
        )
        .unwrap();
        let mut headers = std::collections::HashMap::new();
        headers.insert("authorization".to_string(), signed.authorization.clone());
        headers.insert("x-amz-date".to_string(), signed.amz_date.clone());
        headers.insert("x-amz-x509".to_string(), signed.x509_header.clone());
        headers.insert("content-type".to_string(), "application/json".to_string());
        headers.insert("host".to_string(), signed.host.clone());
        let genuine = CapturedRequest {
            method: Method::Post,
            uri: "/sessions".into(),
            headers: headers.clone(),
            body: signed.body.clone().into_bytes(),
        };
        verify_rsa_request(&genuine, &material.public_key).expect("the genuine request verifies");
        let tampered = CapturedRequest {
            body: signed.body.replace("3600", "7200").into_bytes(),
            ..genuine
        };
        assert!(
            verify_rsa_request(&tampered, &material.public_key).is_err(),
            "a body altered after signing does not verify"
        );
        log.line("vacuity guard: wrong key and tampered body are refused");
    }

    // ---- Negative control: an ECDSA identity names the ECDSA algorithm and this RSA-only endpoint refuses it. ----
    {
        let key_pair = rcgen::KeyPair::generate().unwrap();
        let params = rcgen::CertificateParams::new(vec!["ec.ah.test".to_string()]).unwrap();
        let cert = params.self_signed(&key_pair).unwrap();
        let identity =
            X509Identity::from_pem(&cert.pem(), &Secret::new(key_pair.serialize_pem())).unwrap();
        let signed = sign_create_session(
            &identity,
            &request(&endpoint.server.base_url),
            chrono::Utc::now(),
        )
        .unwrap();
        assert!(
            signed.authorization.starts_with("AWS4-X509-ECDSA-SHA256 "),
            "{}",
            signed.authorization
        );
        assert!(create_session(&identity, &request(&endpoint.server.base_url)).is_err());
        log.line("negative control: ECDSA identity is refused by the RSA endpoint");
    }
}
