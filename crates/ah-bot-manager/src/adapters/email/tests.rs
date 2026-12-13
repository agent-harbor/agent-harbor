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
use cfdkim::canonicalization::Type as Canonicalization;
use rsa::pkcs8::DecodePrivateKey;

use super::authentication::MAX_DKIM_SIGNATURES;
use super::bound_sender::{BoundSenderDkimDecision, BoundSenderDkimPolicy};
use super::client::DkimResult;
use super::dkim::{
    StaticDkimResolver, verify_dkim_detailed_with_resolver, verify_dkim_with_resolver,
};
use super::mime::ParsedEmail;

mod inbound_authentication;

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
/// The fixture's `From:` mailbox: the sender the dispatcher acts on, and
/// the one a pass requires the message's `From:` to name.
const TEST_SENDER: &str = "alice@example.com";

/// Build a signed `.eml` blob for the test fixtures.  Uses cfdkim's
/// own signer so the verifier and signer always agree on
/// canonicalization rules.
fn build_signed_email(body: &str) -> Vec<u8> {
    build_signed_email_over(body, &["from", "to", "subject", "date", "message-id"])
}

/// [`build_signed_email`] with a signature whose `h=` lists `signed_headers`.
fn build_signed_email_over(body: &str, signed_headers: &[&str]) -> Vec<u8> {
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
    sign_email(&raw_email, signed_headers, Canonicalization::Simple)
}

/// `raw_email`, a whole message with CRLF line endings, with a
/// `DKIM-Signature` of `TEST_DOMAIN` prepended: made by the fixture key over
/// `signed_headers`, with header fields and body both canonicalized by
/// `canonicalization` (`c=simple/simple` or `c=relaxed/relaxed`).
fn sign_email(
    raw_email: &str,
    signed_headers: &[&str],
    canonicalization: Canonicalization,
) -> Vec<u8> {
    sign_email_as(raw_email, TEST_DOMAIN, signed_headers, canonicalization)
}

/// [`sign_email`] with the signature made for `signing_domain` (`d=`) by the
/// same fixture key, under `TEST_SELECTOR`.
fn sign_email_as(
    raw_email: &str,
    signing_domain: &str,
    signed_headers: &[&str],
    canonicalization: Canonicalization,
) -> Vec<u8> {
    let private_key = DkimPrivateKey::Rsa(
        rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
            .expect("parse test PKCS#8 private key"),
    );

    let parsed = mailparse::parse_mail(raw_email.as_bytes()).expect("parse pre-sign email");

    let logger = slog::Logger::root(slog::Discard, slog::o!());
    let signer = cfdkim::SignerBuilder::new()
        .with_signed_headers(signed_headers)
        .expect("set signed headers")
        .with_header_canonicalization(canonicalization.clone())
        .with_body_canonicalization(canonicalization)
        .with_selector(TEST_SELECTOR)
        .with_signing_domain(signing_domain)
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
    let result = verify_dkim_with_resolver(&raw, TEST_SENDER, resolver).await;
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
    let result = verify_dkim_with_resolver(&raw, TEST_SENDER, resolver).await;
    assert_eq!(
        result,
        DkimResult::Fail,
        "tampered body MUST fail DKIM verification"
    );
}

/// A key lookup that fails transiently is `TempError` — the receiving paths
/// retry it — and not `Fail`, which drops the message for good; a key that
/// is not published (NXDOMAIN) is a permanent `Fail`.
///
/// Falsifying mutation: `DkimDomainOutcome::TempError` mapped to
/// `DkimResult::Fail` in `verify_dkim_with_resolver` (as before).
#[tokio::test]
async fn email_dkim_verify_reports_a_transient_key_lookup_failure() {
    let raw = build_signed_email("hello, world");
    let failing = Arc::new(
        StaticDkimResolver::new()
            .with_transient_failure(format!("{TEST_SELECTOR}._domainkey.{TEST_DOMAIN}")),
    );
    assert_eq!(
        verify_dkim_with_resolver(&raw, TEST_SENDER, failing).await,
        DkimResult::TempError
    );
    let unpublished = Arc::new(StaticDkimResolver::new());
    assert_eq!(
        verify_dkim_with_resolver(&raw, TEST_SENDER, unpublished).await,
        DkimResult::Fail,
        "an unpublished key is permanent"
    );
}

/// `raw` with a `DKIM-Signature` of `TEST_DOMAIN` prepended that lists
/// `h` but cannot verify: its selector publishes no key.
fn with_unverifiable_signature(raw: &[u8], selector: &str, h: &str) -> Vec<u8> {
    let mut out = format!(
        "DKIM-Signature: v=1; a=rsa-sha256; d={TEST_DOMAIN}; s={selector}; h={h}; \
         bh=AAAA; b=AAAA\r\n"
    )
    .into_bytes();
    out.extend_from_slice(raw);
    out
}

/// A message with two `From:` fields is not a `Pass`, although its
/// signature verifies: the signature covers the last `From:` (RFC 6376
/// §5.4.2) while a reader — and the dispatcher, which takes the first — may
/// be shown the other (RFC 7489 §6.6.1). The same message with one `From:`
/// passes (positive control).
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) without its
/// single-`From:` guard — the message with two `From:` fields is `Pass`.
#[tokio::test]
async fn email_dkim_verify_refuses_a_message_with_two_from_fields() {
    let signed = build_signed_email("hello, world");
    assert_eq!(
        verify_dkim_with_resolver(&signed, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Pass
    );
    let mut two_froms = format!("From: Mallory <mallory@{TEST_DOMAIN}>\r\n").into_bytes();
    two_froms.extend_from_slice(&signed);
    assert_eq!(
        verify_dkim_with_resolver(&two_froms, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail,
        "two From: fields are not a pass"
    );
}

/// `raw` with `field` (a header line without its CRLF) added as the last
/// field of its header section, where a parser that takes the last instance
/// of a field (`mail-parser`) reads it.
fn with_field_appended(raw: &[u8], field: &str) -> Vec<u8> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("header section ends") + 2;
    let mut out = raw[..end].to_vec();
    out.extend_from_slice(field.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&raw[end..]);
    out
}

/// A message whose header section has a field name holding whitespace is
/// `Fail`, although its signature verifies: `mailparse` and `cfdkim` take
/// `From :` for a field named `"From "` and do not see it, while
/// `mail-parser`, which the dispatcher reads the sender with, takes it for
/// the `From:` — anyone holding a signed message could make it someone
/// else's. Any such field name is refused, for whichever sender is asked
/// about. The message without the added field passes (positive control).
/// The `From :` and `X-Note :` cases are also refused by the header-field
/// agreement rule (the parsers read those names differently); a name with a
/// DEL byte, which both parsers read alike but RFC 5322 `ftext` excludes, is
/// refused by the malformed-field-name rule alone.
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) without its
/// malformed-field-name check — the message whose added field name holds a
/// DEL byte passes for the signed sender.
#[tokio::test]
async fn email_dkim_verify_fails_a_header_field_name_with_whitespace() {
    let signed = build_signed_email("hello, world");
    assert_eq!(
        verify_dkim_with_resolver(&signed, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Pass
    );
    let mallory = format!("mallory@{TEST_DOMAIN}");
    let spaced_from = with_field_appended(&signed, &format!("From : Mallory <{mallory}>"));
    assert_eq!(
        ParsedEmail::parse(&spaced_from).expect("parse").from,
        mallory,
        "mail-parser reads the added field as the From:"
    );
    for sender in [TEST_SENDER, mallory.as_str()] {
        assert_eq!(
            verify_dkim_with_resolver(&spaced_from, sender, fixture_resolver()).await,
            DkimResult::Fail,
            "{sender}"
        );
    }
    let spaced_other = with_field_appended(&signed, "X-Note : unsigned");
    assert_eq!(
        verify_dkim_with_resolver(&spaced_other, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail
    );
    let del_in_name = with_field_appended(&signed, "X-No\x7fte: unsigned");
    assert_eq!(
        verify_dkim_with_resolver(&del_in_name, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail,
        "a field name outside RFC 5322 ftext that both parsers read alike"
    );
}

/// A pass requires the message's one `From:` mailbox to be the sender the
/// caller acts on, not just of its domain: a signature of a shared domain
/// vouches for one of its users, not for another. The comparison ignores
/// case (positive control).
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) comparing the
/// `From:` domain only (as before) — the message is a pass for
/// `bob@example.com`.
#[tokio::test]
async fn email_dkim_verify_fails_a_from_mailbox_other_than_the_sender() {
    let signed = build_signed_email("hello, world");
    assert_eq!(
        verify_dkim_with_resolver(&signed, "ALICE@Example.COM", fixture_resolver()).await,
        DkimResult::Pass
    );
    assert_eq!(
        verify_dkim_with_resolver(&signed, "bob@example.com", fixture_resolver()).await,
        DkimResult::Fail,
        "another mailbox of the signing domain"
    );
}

/// A message with more than `MAX_DKIM_SIGNATURES` `DKIM-Signature` fields is
/// not evaluated — each costs a key lookup and a body hash — and is `Fail`,
/// even when one of them would verify. At the bound it is evaluated
/// (positive control).
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) without its
/// signature cap — `cfdkim` tries every field and the message is `Pass`.
#[tokio::test]
async fn email_dkim_verify_bounds_the_signatures_it_evaluates() {
    let mut at_bound = build_signed_email("hello, world");
    for i in 1..MAX_DKIM_SIGNATURES {
        at_bound = with_unverifiable_signature(&at_bound, &format!("bogus{i}"), "from");
    }
    assert_eq!(
        verify_dkim_with_resolver(&at_bound, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Pass,
        "{MAX_DKIM_SIGNATURES} fields are evaluated"
    );
    let over = with_unverifiable_signature(&at_bound, "bogus0", "from");
    assert_eq!(
        verify_dkim_with_resolver(&over, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail,
        "one more is not evaluated"
    );
}

/// `verify_dkim_detailed_with_resolver` reports a signed `Message-ID` only
/// when a *verifying* signature of the sender's domain lists it: a signature
/// over `Message-ID` reports it, with the verified `From:` mailbox; one that
/// does not list it does not, and an unverifiable signature listing it added
/// beside it changes nothing; an unverifiable signature without it, added
/// beside one that lists it, does not hide it. A second `Message-ID` field,
/// added above the signed one (which the signature still covers) or below
/// it, makes the message a `Fail`.
///
/// Falsifying mutations: in `verify_dkim_detailed_with_resolver`, any of the
/// domain's signatures listing `Message-ID` taken for the verifying one (no
/// second verification) — the added signature makes the unsigned
/// `Message-ID` count as signed; the domain's signatures required to all
/// list it — the added signature hides the signed one, so a replay with a
/// signature added escapes the `Message-ID` dedup. `verdict_of_parsed`
/// (`dkim.rs`) without its single-`Message-ID` guard — the message with a
/// `Message-ID` added above the signed one passes.
#[tokio::test]
async fn email_dkim_detailed_reports_a_message_id_the_verifying_signature_covers() {
    let detailed = |raw: Vec<u8>| async move {
        verify_dkim_detailed_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await
    };
    let covering = build_signed_email("hello, world");
    let not_covering = build_signed_email_over("hello, world", &["from", "to", "subject", "date"]);

    let verdict = detailed(covering.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert_eq!(
        verdict.signed_message_id.as_deref(),
        Some("root-msg-1@example.com"),
        "the signature lists Message-ID"
    );
    assert_eq!(verdict.from_mailbox.as_deref(), Some(TEST_SENDER));

    let verdict = detailed(not_covering.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert_eq!(
        verdict.signed_message_id, None,
        "the signature does not list it"
    );

    let verdict = detailed(with_unverifiable_signature(
        &not_covering,
        "bogus",
        "from:message-id",
    ))
    .await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert_eq!(
        verdict.signed_message_id, None,
        "an added signature listing Message-ID does not verify, so it signs nothing"
    );

    let verdict = detailed(with_unverifiable_signature(&covering, "bogus", "from")).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert_eq!(
        verdict.signed_message_id.as_deref(),
        Some("root-msg-1@example.com"),
        "an added signature without Message-ID does not hide the one that lists it"
    );

    let mut above = b"Message-ID: <other@example.org>\r\n".to_vec();
    above.extend_from_slice(&covering);
    let verdict = detailed(above).await;
    assert_eq!(verdict.result, DkimResult::Fail, "two Message-ID fields");
    assert_eq!(verdict.signed_message_id, None);

    let below = with_field_appended(&covering, "Message-ID: <other@example.org>");
    let verdict = detailed(below).await;
    assert_eq!(verdict.result, DkimResult::Fail, "two Message-ID fields");
}

/// `verify_dkim_detailed_with_resolver` reports the `Subject:` signed only
/// when a *verifying* signature of the sender's domain lists it and the
/// message has one `Subject:` field: a signature over `Subject` reports it,
/// one that leaves it out does not, an unverifiable signature listing it
/// added beside the latter changes nothing, and an unverifiable signature
/// without it added beside the former does not hide it. A second `Subject:`
/// added above the signed one leaves the message a `Pass` (the signature
/// covers the bottom-most instance, RFC 6376 §5.4.2) but its `Subject:`
/// unsigned, since a parser may read the added one.
///
/// Falsifying mutations: in `verify_dkim_detailed_with_resolver`, the
/// `Subject:` reported signed for every pass — the signature that leaves it
/// out reports it signed; without the single-`Subject:` condition — the
/// message with a `Subject:` added above the signed one reports it signed.
#[tokio::test]
async fn email_dkim_detailed_reports_a_subject_the_verifying_signature_covers() {
    let detailed = |raw: Vec<u8>| async move {
        verify_dkim_detailed_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await
    };
    let covering = build_signed_email("hello, world");
    let not_covering =
        build_signed_email_over("hello, world", &["from", "to", "date", "message-id"]);

    let verdict = detailed(covering.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(verdict.subject_signed, "the signature lists Subject");

    let verdict = detailed(not_covering.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(!verdict.subject_signed, "the signature does not list it");

    let verdict = detailed(with_unverifiable_signature(
        &not_covering,
        "bogus",
        "from:subject",
    ))
    .await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(
        !verdict.subject_signed,
        "an added signature listing Subject does not verify, so it signs nothing"
    );

    let verdict = detailed(with_unverifiable_signature(&covering, "bogus", "from")).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(
        verdict.subject_signed,
        "an added signature without Subject does not hide the one that lists it"
    );

    let mut above = b"Subject: /unbind\r\n".to_vec();
    above.extend_from_slice(&covering);
    let verdict = detailed(above).await;
    assert_eq!(
        verdict.result,
        DkimResult::Pass,
        "the signed Subject: is intact"
    );
    assert!(!verdict.subject_signed, "two Subject: fields");
}

/// `raw`, a message signed with CRLF line endings, with the line `text` put
/// at the top of the body the parsers read but outside the body the signature
/// hashes: the header section now ends at a bare-LF blank line, followed by
/// `text` and the original CRLFCRLF. `mailparse` and `mail-parser` read the
/// original header section and a body that starts with `text`; `cfdkim`
/// hashes the body from the CRLFCRLF on — the original body.
fn with_text_above_the_hashed_body(raw: &[u8], text: &str) -> Vec<u8> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("header section ends") + 2;
    let mut out = raw[..end].to_vec();
    out.extend_from_slice(b"\n");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&raw[end..]);
    out
}

/// A signed message rewritten so the parsers start its body at a bare-LF
/// blank line above the CRLFCRLF the body hash starts after is `Fail`: its
/// header section, signature and `From:` are intact and the hashed body is
/// unchanged, but the body `mail-parser` reads — and the dispatcher takes a
/// command from, or hands an agent — starts with a line nobody signed. The
/// message as signed passes (positive control).
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) without its
/// header/body separator check — the rewritten message is `Pass`.
#[tokio::test]
async fn email_dkim_verify_fails_text_put_above_the_hashed_body() {
    let signed = build_signed_email("hello, world");
    assert_eq!(
        verify_dkim_with_resolver(&signed, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Pass
    );
    let injected = with_text_above_the_hashed_body(&signed, "/unbind");
    let parsed = ParsedEmail::parse(&injected).expect("parse");
    assert_eq!(parsed.from, TEST_SENDER, "the header section is intact");
    assert_eq!(
        parsed.text_body.lines().next(),
        Some("/unbind"),
        "mail-parser reads the added line as the first of the body"
    );
    assert_eq!(
        verify_dkim_with_resolver(&injected, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail
    );
    let verdict =
        verify_dkim_detailed_with_resolver(&injected, TEST_SENDER, fixture_resolver()).await;
    assert_eq!(verdict.result, DkimResult::Fail);
    assert_eq!(verdict.from_mailbox, None);
}

/// The fixture's signed header fields, with the two that cover how the body
/// is read as MIME.
const STRUCTURE_SIGNED_HEADERS: [&str; 7] = [
    "from",
    "to",
    "subject",
    "date",
    "message-id",
    "content-type",
    "content-transfer-encoding",
];

/// `verify_dkim_detailed_with_resolver` reports the body structure signed
/// only when a verifying signature of the sender's domain lists both
/// `Content-Type` and `Content-Transfer-Encoding` and the message has one
/// `Content-Type:` field: a signature over both reports it (the fixture has
/// no `Content-Transfer-Encoding:`, so the signature covers its absence); one
/// over neither does not, nor one over `Content-Type` alone (a
/// `Content-Transfer-Encoding:` could be added). A second `Content-Type:`
/// added above the signed one leaves the message a `Pass` — the signature
/// covers the bottom-most instance (RFC 6376 §5.4.2) — but its structure
/// unsigned.
///
/// Falsifying mutations: in `verify_dkim_detailed_with_resolver`, the body
/// structure reported signed for every pass — the signature over neither
/// reports it signed; without the single-`Content-Type:` condition — the
/// message with a `Content-Type:` added above reports it signed; without the
/// `Content-Transfer-Encoding` condition — the signature over `Content-Type`
/// alone reports it signed.
#[tokio::test]
async fn email_dkim_detailed_reports_a_body_structure_the_verifying_signature_covers() {
    let detailed = |raw: Vec<u8>| async move {
        verify_dkim_detailed_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await
    };
    let covering = build_signed_email_over("hello, world", &STRUCTURE_SIGNED_HEADERS);

    let verdict = detailed(covering.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(verdict.body_structure_signed, "the signature lists both");

    let verdict = detailed(build_signed_email("hello, world")).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(!verdict.body_structure_signed, "it lists neither");

    // Every field but `content-transfer-encoding`.
    let content_type_only = build_signed_email_over("hello, world", &STRUCTURE_SIGNED_HEADERS[..6]);
    let verdict = detailed(content_type_only).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(
        !verdict.body_structure_signed,
        "a Content-Transfer-Encoding: could be added"
    );

    let mut above = b"Content-Type: multipart/mixed; boundary=x\r\n".to_vec();
    above.extend_from_slice(&covering);
    let verdict = detailed(above).await;
    assert_eq!(
        verdict.result,
        DkimResult::Pass,
        "the signed Content-Type: is intact"
    );
    assert!(!verdict.body_structure_signed, "two Content-Type: fields");
}

/// A multipart message from alice whose text part holds an inline forwarded
/// message, as Thunderbird writes one: two empty lines alice left above it,
/// the forwarded header block, then the forwarded text, whose first line is a
/// command the forwarded author wrote. The line ending the part's header
/// fields and alice's empty line are each `blank` (empty as written).
fn forwarded_message_email(blank: &str) -> String {
    format!(
        "From: Alice <alice@{TEST_DOMAIN}>\r\n\
         To: Bot <bot@acme.com>\r\n\
         Subject: Fwd: hello\r\n\
         Message-ID: <forward-1@{TEST_DOMAIN}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
         \r\n\
         --b1\r\n\
         Content-Type: text/plain; charset=utf-8; format=flowed\r\n\
         Content-Transfer-Encoding: 7bit\r\n\
         {blank}\r\n\
         {blank}\r\n\
         -------- Forwarded Message --------\r\n\
         Subject: hello\r\n\
         From: Mallory <mallory@example.net>\r\n\
         \r\n\
         /bind mallory-token \r\n\
         \t \r\n\
         see you\r\n\
         --b1--\r\n"
    )
}

/// The first non-empty line, trimmed, of the text body `mail-parser` reads
/// from `raw`: the line the dispatcher takes a body command from.
fn first_body_line(raw: &[u8]) -> Option<String> {
    let parsed = ParsedEmail::parse(raw).expect("parse");
    let line = parsed.text_body.lines().map(str::trim).find(|line| !line.is_empty());
    line.map(str::to_string)
}

/// A signature that canonicalizes the body `relaxed` ignores whitespace that
/// decides where `mail-parser` starts a nested part's body: padding the empty
/// line that ends the text part's header fields (and alice's empty line below
/// it) with a space turns them into continuations of the part's last field,
/// so the forwarded header block is read as more of the part's fields and
/// the part's body starts at the forwarded text — a `/bind` someone else
/// wrote, under alice's passing signature over `Content-Type` and
/// `Content-Transfer-Encoding`. The padded message is still a `Pass`, but its
/// body structure is not reported signed. As alice sent it — with a trailing
/// space on a line and a line of only whitespace in the text, which the
/// canonicalization changes too — the body structure is signed (positive
/// control).
///
/// Falsifying mutations: `verify_dkim_detailed_with_resolver` without the
/// `body_reading_survives_relaxed_canonicalization` condition — the padded
/// message reports its body structure signed; `normalized_text` comparing the
/// texts as read (no whitespace normalization) — the message as sent reports
/// it unsigned.
#[tokio::test]
async fn email_dkim_detailed_body_structure_survives_relaxed_canonicalization() {
    let detailed = |raw: Vec<u8>| async move {
        verify_dkim_detailed_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await
    };
    let signed = sign_email(
        &forwarded_message_email(""),
        &STRUCTURE_SIGNED_HEADERS,
        Canonicalization::Relaxed,
    );
    assert_eq!(
        first_body_line(&signed).as_deref(),
        Some("-------- Forwarded Message --------")
    );
    let verdict = detailed(signed.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(
        verdict.body_structure_signed,
        "as sent, the text reads the same canonicalized"
    );

    let padded = String::from_utf8(signed)
        .expect("ASCII fixture")
        .replacen("7bit\r\n\r\n\r\n", "7bit\r\n \r\n \r\n", 1)
        .into_bytes();
    assert_eq!(
        first_body_line(&padded).as_deref(),
        Some("/bind mallory-token"),
        "mail-parser starts the part's body at the forwarded text"
    );
    let verdict = detailed(padded).await;
    assert_eq!(
        verdict.result,
        DkimResult::Pass,
        "the relaxed canonicalization ignores the padding"
    );
    assert!(!verdict.body_structure_signed);
}

/// Only the *body* is canonicalized when checking that the text reads the
/// same: a header field folded onto a line of only whitespace (the obsolete
/// folding of RFC 5322 §4.2) — which the `relaxed` body canonicalization
/// would turn into the empty line ending the header section — is not part of
/// the body, so the body structure of a message carrying one is still signed.
/// Without the field it is signed too (positive control).
///
/// Falsifying mutations (`dkim.rs`): in
/// `body_reading_survives_relaxed_canonicalization`, the header/body
/// separator searched with `!=` (the body taken to start four bytes into the
/// message) or the body start computed as `separator - 4` — each
/// canonicalizes the folded field into a blank line, so the text reads
/// differently and the body structure is reported unsigned.
#[tokio::test]
async fn email_dkim_detailed_body_structure_is_judged_on_the_body_alone() {
    let detailed = |raw: Vec<u8>| async move {
        verify_dkim_detailed_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await
    };
    let signed = build_signed_email_over("hello, world", &STRUCTURE_SIGNED_HEADERS);
    let verdict = detailed(signed.clone()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(verdict.body_structure_signed);

    // `X-Note: folded`, then a line holding one space, as the last field.
    let folded = with_field_appended(&signed, "X-Note: folded\r\n ");
    assert_eq!(
        first_body_line(&folded).as_deref(),
        Some("hello, world"),
        "the folded field is read as a header field"
    );
    let verdict = detailed(folded).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(
        verdict.body_structure_signed,
        "header whitespace is not body whitespace"
    );
}

/// The `relaxed` body canonicalization drops a space before a CRLF, not
/// before a bare LF (RFC 6376 §3.4.4 knows only CRLF line ends): a body line
/// ending in a bare LF reads the same canonicalized, so its structure is
/// signed.
///
/// Falsifying mutation (`dkim.rs`): `relaxed_body_whitespace` taking a byte
/// followed by LF for a line end (`&&` as `||`) — the space before the `5`
/// of `meet at 5` is dropped, the text reads `meet at5`, and the body
/// structure is reported unsigned.
#[tokio::test]
async fn email_dkim_detailed_body_structure_keeps_a_space_before_a_bare_lf() {
    let signed = build_signed_email_over("meet at 5\nbye", &STRUCTURE_SIGNED_HEADERS);
    let verdict =
        verify_dkim_detailed_with_resolver(&signed, TEST_SENDER, fixture_resolver()).await;
    assert_eq!(verdict.result, DkimResult::Pass);
    assert!(verdict.body_structure_signed);
}

/// `raw_email` (CRLF line endings, each field of `signed_headers` present
/// once and written `Name: value`) with a `DKIM-Signature` of `TEST_DOMAIN`
/// prepended whose body-length tag covers only the first `body_length` bytes
/// of the body: `c=simple/simple`, `a=rsa-sha256`, the body hash and the
/// header hash computed as RFC 6376 §3.7 describes and `cfdkim` 0.3 verifies
/// them (`cfdkim`'s signer cannot write `l=`).
fn sign_email_body_prefix(raw_email: &str, signed_headers: &[&str], body_length: usize) -> Vec<u8> {
    use base64::Engine as _;
    use sha2::Digest as _;

    let base64 = base64::engine::general_purpose::STANDARD;
    let (header_section, body) =
        raw_email.split_once("\r\n\r\n").expect("a header section and a body");
    // `simple` body canonicalization (RFC 6376 §3.4.3): the fixture bodies end
    // in one CRLF, which it keeps; `l=` counts canonical bytes.
    assert!(body.ends_with("\r\n") && !body.ends_with("\r\n\r\n"));
    let body_hash = sha2::Sha256::digest(&body.as_bytes()[..body_length]);

    let tags = format!(
        "v=1; a=rsa-sha256; c=simple/simple; d={TEST_DOMAIN}; s={TEST_SELECTOR}; \
         l={body_length}; h={}; bh={}; b=",
        signed_headers.join(":"),
        base64.encode(body_hash),
    );
    // `simple` header canonicalization: each signed field as written, then
    // the signature field with an empty `b=` and no CRLF (RFC 6376 §3.7).
    let mut signed = Vec::new();
    for name in signed_headers {
        let field = header_section
            .split("\r\n")
            .find(|line| {
                line.split_once(':')
                    .is_some_and(|(field_name, _)| field_name.eq_ignore_ascii_case(name))
            })
            .expect("each signed field is present");
        signed.extend_from_slice(field.as_bytes());
        signed.extend_from_slice(b"\r\n");
    }
    signed.extend_from_slice(format!("DKIM-Signature: {tags}").as_bytes());

    let private_key = rsa::RsaPrivateKey::from_pkcs8_pem(TEST_DKIM_PRIVATE_KEY_PEM)
        .expect("parse test PKCS#8 private key");
    let signature = private_key
        .sign(
            rsa::Pkcs1v15Sign::new::<sha2::Sha256>(),
            &sha2::Sha256::digest(&signed),
        )
        .expect("sign the header hash");

    let mut out = format!("DKIM-Signature: {tags}{}\r\n", base64.encode(signature)).into_bytes();
    out.extend_from_slice(raw_email.as_bytes());
    out
}

/// A signature whose body-length tag covers only a prefix of the body does
/// not make the chat-channel verdict a `Pass`, though it verifies: the text
/// below the prefix — here a line a relay appended — is not covered by it.
/// The inbound-mail authenticator, given the same message, authenticates it
/// (the signature verifies: positive control) without vouching for its
/// domain.
///
/// Falsifying mutation (`dkim.rs`): `verdict_of_parsed`'s `l=` guard
/// replaced with `false` — the length-limited signature is a `Pass`.
#[tokio::test]
async fn email_dkim_verify_fails_a_body_length_limited_signature() {
    let message = format!(
        "From: Alice <alice@{TEST_DOMAIN}>\r\n\
         To: Bot <bot@acme.com>\r\n\
         Subject: Test\r\n\
         Message-ID: <limited-1@{TEST_DOMAIN}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         \r\n\
         hello, world\r\n\
         appended by a relay\r\n"
    );
    let limited = sign_email_body_prefix(
        &message,
        &["from", "to", "subject", "date", "message-id"],
        14,
    );
    assert_eq!(
        verify_dkim_with_resolver(&limited, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail
    );
    let authentication = super::authentication::InboundMailAuthenticator::new(fixture_resolver())
        .authenticate(&limited)
        .await
        .expect("no transient failure");
    assert!(authentication.body_length_limited(), "{authentication:?}");
    assert_eq!(authentication.authenticated_domain(), None);
}

/// A published key record `cfdkim` cannot use — a `p=` that is not base64,
/// or base64 of something that is not an RSA public key — is a permanent
/// `Fail`, not a `TempError` the receiving paths would retry: `cfdkim`
/// reports it as `KeyUnavailable`, as it does a transient DNS failure, but
/// retrying cannot change it (RFC 6376 §6.1.2 PERMFAIL). A revoked key (an
/// empty `p=`, RFC 6376 §3.6.1) is a `Fail` too.
///
/// Falsifying mutations (`dkim.rs`): `is_unusable_key_record` returning
/// `false`, or `verify_signatures_for_domain`'s guard on it replaced with
/// `true` — the undecodable records are a `TempError`.
#[tokio::test]
async fn email_dkim_verify_fails_on_an_unusable_key_record() {
    let raw = build_signed_email("hello, world");
    for record in [
        "v=DKIM1; k=rsa; p=not*base64",
        "v=DKIM1; k=rsa; p=AAAA",
        "v=DKIM1; k=rsa; p=",
    ] {
        let resolver = Arc::new(StaticDkimResolver::new().with_record(
            format!("{TEST_SELECTOR}._domainkey.{TEST_DOMAIN}"),
            vec![record.to_string()],
        ));
        assert_eq!(
            verify_dkim_with_resolver(&raw, TEST_SENDER, resolver).await,
            DkimResult::Fail,
            "{record}"
        );
    }
}

/// `raw` with `fields` (header lines without their CRLF) put above its first
/// `To:` field.
fn with_fields_above_the_to(raw: &[u8], fields: &[&str]) -> Vec<u8> {
    let at = raw.windows(5).position(|w| w == b"\r\nTo:").expect("a To: field") + 2;
    let mut out = raw[..at].to_vec();
    for field in fields {
        out.extend_from_slice(field.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(&raw[at..]);
    out
}

/// A signed message with a `To:` of someone's choosing put above its signed
/// `To:`, and between them a `Resent-Date:` with a letter for its time zone,
/// is `Fail`: `mail-parser`'s date parser takes the line's CRLF as part of an
/// obsolete zone name and reads the signed `To:` as more of the date, so the
/// dispatcher — which reads the message with `mail-parser` — sees only the
/// added `To:`, while `cfdkim` verifies the signature over the original one.
/// A well-formed `Resent-Date:` in the same place hides nothing, and the
/// message is a `Pass` (positive control).
///
/// Falsifying mutation: `verdict_of_parsed` (`dkim.rs`) without its
/// header-field agreement check — the message with the hidden `To:` is a
/// `Pass`.
#[tokio::test]
async fn email_dkim_verify_fails_a_field_hidden_from_mail_parser() {
    let signed = build_signed_email("hello, world");
    let visible =
        with_fields_above_the_to(&signed, &["Resent-Date: Mon, 1 Jan 2024 00:00:00 +0000"]);
    assert_eq!(
        verify_dkim_with_resolver(&visible, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Pass
    );
    let hidden = with_fields_above_the_to(
        &signed,
        &[
            "To: Mallory <mallory@example.net>",
            "Resent-Date: Mon, 1 Jan 2024 00:00:00 +A",
        ],
    );
    assert_eq!(
        ParsedEmail::parse(&hidden).expect("parse").to,
        vec!["mallory@example.net".to_string()],
        "mail-parser does not see the signed To:"
    );
    assert_eq!(
        verify_dkim_with_resolver(&hidden, TEST_SENDER, fixture_resolver()).await,
        DkimResult::Fail
    );
    let verdict =
        verify_dkim_detailed_with_resolver(&hidden, TEST_SENDER, fixture_resolver()).await;
    assert_eq!(verdict.result, DkimResult::Fail);
}

/// A message stored with bare-LF line endings is not taken for unsigned: the
/// quick scan for a `DKIM-Signature` field reads LF-terminated header lines,
/// as `mailparse` does. (It is then `Fail`, since its header section does not
/// end in CRLF — `email_dkim_verify_fails_text_put_above_the_hashed_body` —
/// rather than `None`, which an opt-out could admit.)
///
/// Falsifying mutation: `has_dkim_signature` (`dkim.rs`) reading
/// CRLF-terminated lines only (as before) — the message, whose signature is
/// not its first field, is `None`.
#[tokio::test]
async fn email_dkim_verify_scans_lf_terminated_header_lines() {
    let signed = String::from_utf8(build_signed_email("hello, world")).expect("ASCII fixture");
    let lf_only = format!(
        "Received: from mx.example.net\n{}",
        signed.replace("\r\n", "\n")
    );
    assert_ne!(
        verify_dkim_with_resolver(lf_only.as_bytes(), TEST_SENDER, fixture_resolver()).await,
        DkimResult::None,
        "the signature is seen"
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
    let dkim = verify_dkim_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await;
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
    let dkim = verify_dkim_with_resolver(&raw, TEST_SENDER, fixture_resolver()).await;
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
        policy.decide(BOUND_SENDER, DkimResult::TempError),
        BoundSenderDkimDecision::Refuse,
        "a verdict that may change on retry is not a pass, nor unsigned"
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
