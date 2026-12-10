// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M1 adapter unit tests.
//!
//! Three verification entries from the spec land here:
//!
//! 1. `email_dkim_verify_passes_signed_message` — load a pre-signed
//!    `.eml` fixture; verify_dkim with the test-resolver returning
//!    the fixture's public TXT record returns `DkimResult::Pass`.
//! 2. `email_dkim_verify_rejects_tampered_body` — flip one byte of
//!    the body; verify_dkim returns `DkimResult::Fail`.
//! 3. `email_mime_parse_extracts_threading_headers` — parse a
//!    multi-thread `.eml`; assert `Message-ID`, `In-Reply-To`,
//!    `References` are all extracted.
//!
//! The DKIM tests use a pre-generated RSA-1024 keypair (small for
//! fast tests; production uses RSA-2048) and ship the public TXT
//! record as a fixture string.  No DNS lookup happens at test time
//! — the `StaticDkimResolver` returns the fixture's public key for a
//! fixed `selector._domainkey.domain` query.

use std::sync::Arc;

use cfdkim::DkimPrivateKey;
use rsa::pkcs8::DecodePrivateKey;

use super::bound_sender::{BoundSenderDkimDecision, BoundSenderDkimPolicy};
use super::client::DkimResult;
use super::dkim::{StaticDkimResolver, verify_dkim_with_resolver};
use super::mime::ParsedEmail;

/// Private key (PKCS#8 PEM) the test-suite uses to sign fixtures.
/// 1024-bit RSA — fast to verify, weak enough we'd never use it in
/// production but plenty for proving the verifier round-trips.
///
/// Generated with:
/// ```text
/// openssl genrsa 1024 | openssl pkcs8 -topk8 -nocrypt
/// ```
const TEST_DKIM_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIICdgIBADANBgkqhkiG9w0BAQEFAASCAmAwggJcAgEAAoGBAL/VOnQQ25cUJVpM\n\
z6xjPNLfzbD+ZbuWBc7gyDARMooqVa9kOLidrq5lxkt7K4Nb8CcE9+OxpZBQ42Rk\n\
LvMGHAa+1rgoYysTDROJotzOHhGK2EpvNonJ4wQYY8kqvNritZR+dch+1otOBbCn\n\
4t/6ghsHQISetDDPZpZr4G0XOtHVAgMBAAECgYEAjkw3bf1LRohVJOSxcCi055/I\n\
TrCG+l1QtaMcHDvFh6Pbp5zqTlf5SbiJHViicHB0dh1DXI1cSO8XnlKKWQ+BHVy1\n\
SYQWhis5L8H7+UfaqOJCn0nOht27loyd2rcsB32Y5THvmDsa6/WF5+RYlUs3ZTN5\n\
nJA+nBXZKoq6/vdFPgECQQD5y1riMViaBr38ICLg0Nyorp8QB/QlRAHh2seA6ZDr\n\
vZm8x2vRm3KSSk0pPeLEWPwW0EaLFy3eRdm+upxoLuyVAkEAxJk/4gEGu8z42CxL\n\
YnLgHhTka8za5laMILX7PngkWLliTWIZbTDHvYXryYuRH44xmOSD1JgyWAIDZh9p\n\
0R3AQQJAAKXgZHnQSwX9dCv5KzAfgmiBjR8YKQiWIKnanqD8eUASqAS0aOTIVUzQ\n\
Cm1Yqz232a9Mn4u92LfBqtb9FOAaSQJAXfjavk67Rz1cnQffKLm8QuS9ooGTCJLJ\n\
/EDATUXkKbzDLjX77WNptj+zSu05exnevzRLh20Qc1zS/xd43woXgQJAE9u7Fhh2\n\
6LDam7nLXYjgqAQ5oxn81MYUaKJdLdNDE3h3AYkWWHtHOQloGuzGaVYBdavYTkhM\n\
rmhhERw+M4M/uA==\n\
-----END PRIVATE KEY-----\n";

/// Public key TXT record matching the private key above.  This is
/// the value DNS would return for
/// `<selector>._domainkey.<signing_domain>`.
///
/// Extracted with:
/// ```text
/// openssl rsa -in private.pem -pubout -outform DER | base64 -w0
/// ```
const TEST_DKIM_PUBLIC_TXT_RECORD: &str = "v=DKIM1; k=rsa; p=MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC/1Tp0ENuXFCVaTM+sYzzS382w/mW7lgXO4MgwETKKKlWvZDi4na6uZcZLeyuDW/AnBPfjsaWQUONkZC7zBhwGvta4KGMrEw0TiaLczh4RithKbzaJyeMEGGPJKrza4rWUfnXIftaLTgWwp+Lf+oIbB0CEnrQwz2aWa+BtFzrR1QIDAQAB";

const TEST_SELECTOR: &str = "ahtest";
const TEST_DOMAIN: &str = "example.com";

/// Build a signed `.eml` blob for the test fixtures.  Uses cfdkim's
/// own signer so the verifier and signer always agree on
/// canonicalization rules.
fn build_signed_email(body: &str) -> Vec<u8> {
    let private_key = DkimPrivateKey::Rsa(
        rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
            .expect("parse test PKCS#8 private key"),
    );

    let raw_email = format!(
        "From: Alice <alice@{domain}>\r\n\
         To: Bot <bot@acme.com>\r\n\
         Subject: Test\r\n\
         Message-ID: <root-msg-1@{domain}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         {body}\r\n",
        domain = TEST_DOMAIN,
        body = body,
    );

    let parsed = mailparse::parse_mail(raw_email.as_bytes()).expect("parse pre-sign email");

    let signed_headers = ["from", "to", "subject", "date", "message-id"];
    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let signer = cfdkim::SignerBuilder::new()
        .with_signed_headers(&signed_headers)
        .expect("set signed headers")
        .with_selector(TEST_SELECTOR)
        .with_signing_domain(TEST_DOMAIN)
        .with_private_key(private_key)
        .with_logger(&logger)
        .build()
        .expect("build DKIM signer");

    let signature_header = signer.sign(&parsed).expect("sign email");

    let mut out = Vec::new();
    out.extend_from_slice(signature_header.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(raw_email.as_bytes());
    out
}

fn fixture_resolver() -> Arc<StaticDkimResolver> {
    Arc::new(StaticDkimResolver::new().with_record(
        format!("{TEST_SELECTOR}._domainkey.{TEST_DOMAIN}"),
        vec![TEST_DKIM_PUBLIC_TXT_RECORD.to_string()],
    ))
}

#[tokio::test]
async fn email_dkim_verify_passes_signed_message() {
    let raw = build_signed_email("hello, world");
    let resolver = fixture_resolver();
    let result = verify_dkim_with_resolver(&raw, TEST_DOMAIN, resolver).await;
    assert_eq!(
        result,
        DkimResult::Pass,
        "freshly-signed message verifies against the fixture's public key"
    );
}

#[tokio::test]
async fn email_dkim_verify_rejects_tampered_body() {
    let mut raw = build_signed_email("hello, world");
    // Flip one byte of the body (the body sits after the blank
    // CRLFCRLF separator).  Search for it from the end so we don't
    // perturb headers.
    let mut idx = None;
    for i in 0..raw.len().saturating_sub(4) {
        if &raw[i..i + 4] == b"\r\n\r\n" {
            idx = Some(i + 4);
            break;
        }
    }
    let body_start = idx.expect("locate CRLFCRLF separator");
    assert!(body_start < raw.len(), "body present");
    // Mutate the first body byte.
    raw[body_start] = raw[body_start].wrapping_add(1);

    let resolver = fixture_resolver();
    let result = verify_dkim_with_resolver(&raw, TEST_DOMAIN, resolver).await;
    assert_eq!(
        result,
        DkimResult::Fail,
        "tampered body MUST fail DKIM verification"
    );
}

#[test]
fn email_mime_parse_extracts_threading_headers() {
    let raw = b"From: alice@example.com\r\n\
                To: bot@acme.com, project-eng@acme.com\r\n\
                Cc: observer@acme.com\r\n\
                Subject: Re: thread\r\n\
                Message-ID: <reply-2@example.com>\r\n\
                In-Reply-To: <reply-1@example.com>\r\n\
                References: <root@example.com> <reply-1@example.com>\r\n\
                Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
                \r\n\
                body content\r\n";

    let parsed = ParsedEmail::parse(raw).expect("parse email");
    assert_eq!(parsed.message_id, "reply-2@example.com");
    assert_eq!(parsed.in_reply_to.as_deref(), Some("reply-1@example.com"));
    assert_eq!(
        parsed.references,
        vec![
            "root@example.com".to_string(),
            "reply-1@example.com".to_string()
        ]
    );
    assert_eq!(parsed.from, "alice@example.com");
    assert_eq!(
        parsed.to,
        vec![
            "bot@acme.com".to_string(),
            "project-eng@acme.com".to_string()
        ]
    );
    assert_eq!(parsed.cc, vec!["observer@acme.com".to_string()]);
    assert_eq!(parsed.subject, "Re: thread");
    assert!(parsed.text_body.contains("body content"));

    // The triggering thread id is the topmost References entry.
    let event = super::events::parse_email_event(0, raw, DkimResult::Pass).expect("build event");
    assert_eq!(event.thread_id, "root@example.com");

    // Addressed-mention contract: the bot's address matches To/Cc.
    assert!(parsed.addresses_recipient("bot@acme.com"));
    assert!(parsed.addresses_recipient("observer@acme.com"));
    assert!(!parsed.addresses_recipient("someone-else@acme.com"));
}

/// The bound address the DKIM-gate tests send from (the fixture's `From:`).
const BOUND_SENDER: &str = "alice@example.com";

/// A message from the bound address with no `DKIM-Signature` at all: what
/// anyone can send with a forged `From:`.
fn build_unsigned_email() -> Vec<u8> {
    format!(
        "From: Alice <alice@{TEST_DOMAIN}>\r\n\
         To: Bot <bot@acme.com>\r\n\
         Subject: Test\r\n\
         Message-ID: <unsigned-1@{TEST_DOMAIN}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         \r\n\
         please push to main\r\n"
    )
    .into_bytes()
}

#[tokio::test]
async fn email_bound_sender_unsigned_mail_is_refused() {
    let raw = build_unsigned_email();
    let dkim = verify_dkim_with_resolver(&raw, TEST_DOMAIN, fixture_resolver()).await;
    assert_eq!(dkim, DkimResult::None, "the message carries no signature");
    let policy = BoundSenderDkimPolicy::require_pass();
    assert_eq!(
        policy.decide(BOUND_SENDER, dkim),
        BoundSenderDkimDecision::Refuse,
        "unsigned mail from a bound address is refused"
    );
    for verdict in [DkimResult::None, DkimResult::Neutral, DkimResult::Fail] {
        let decision = policy.decide(BOUND_SENDER, verdict);
        assert_eq!(decision, BoundSenderDkimDecision::Refuse, "{verdict:?}");
        assert!(!decision.is_accepted(), "{verdict:?}");
    }
}

#[tokio::test]
async fn email_bound_sender_dkim_pass_is_accepted() {
    let raw = build_signed_email("hello, world");
    let dkim = verify_dkim_with_resolver(&raw, TEST_DOMAIN, fixture_resolver()).await;
    assert_eq!(dkim, DkimResult::Pass);
    let decision = BoundSenderDkimPolicy::require_pass().decide(BOUND_SENDER, dkim);
    assert_eq!(decision, BoundSenderDkimDecision::Accept);
    assert!(decision.is_accepted());
}

#[test]
fn email_bound_sender_opt_out_admits_unsigned_mail_from_that_address_only() {
    let metadata = serde_json::json!({ "dkim_unsigned_opt_out": [" Alice@Example.COM "] });
    let policy = BoundSenderDkimPolicy::from_install_metadata(&metadata).expect("valid opt-out");
    for verdict in [DkimResult::None, DkimResult::Neutral] {
        let decision = policy.decide("ALICE@example.com", verdict);
        assert_eq!(
            decision,
            BoundSenderDkimDecision::AcceptUnsignedByOptOut,
            "{verdict:?}"
        );
        assert!(decision.is_accepted());
    }
    assert_eq!(
        policy.decide(BOUND_SENDER, DkimResult::Pass),
        BoundSenderDkimDecision::Accept
    );
    assert_eq!(
        policy.decide(BOUND_SENDER, DkimResult::Fail),
        BoundSenderDkimDecision::Refuse,
        "an opt-out covers unsigned mail, never a failing signature"
    );
    assert_eq!(
        policy.decide("bob@example.com", DkimResult::None),
        BoundSenderDkimDecision::Refuse,
        "the opt-out names one binding, not the install"
    );
    let absent = BoundSenderDkimPolicy::from_install_metadata(&serde_json::json!({}))
        .expect("no opt-out configured");
    assert_eq!(absent, BoundSenderDkimPolicy::require_pass());
    assert_eq!(
        absent.decide(BOUND_SENDER, DkimResult::None),
        BoundSenderDkimDecision::Refuse
    );
}

#[test]
fn email_bound_sender_opt_out_must_list_explicit_addresses() {
    for value in [
        serde_json::json!("alice@example.com"),
        serde_json::json!(["*"]),
        serde_json::json!(["*@example.com"]),
        serde_json::json!(["example.com"]),
        serde_json::json!(["@example.com"]),
        serde_json::json!(["alice@"]),
        serde_json::json!(["alice @example.com"]),
        serde_json::json!(["alice@example.com\r\nbob@example.com"]),
        serde_json::json!([42]),
    ] {
        let metadata = serde_json::json!({ "dkim_unsigned_opt_out": value.clone() });
        assert!(
            BoundSenderDkimPolicy::from_install_metadata(&metadata).is_err(),
            "{value} is not a list of explicit addresses"
        );
    }
}
