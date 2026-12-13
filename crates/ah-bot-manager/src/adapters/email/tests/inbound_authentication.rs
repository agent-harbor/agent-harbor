// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of [`InboundMailAuthenticator::authenticate`] over
//! fixture DNS: which signatures it evaluates, which it aligns with the
//! `From:` domain, and which DMARC disposition an unauthenticated message
//! carries (the "Policy" section of the `authentication` module
//! documentation).
//!
//! Each fixture message is from `alice@<From domain>` and signed by the
//! fixture key of the parent module for the signing domains named; the
//! fixture resolver publishes that key at `ahtest._domainkey.<domain>` for
//! the domains asked, and each DMARC record asked at `_dmarc.<domain>`. No
//! DMARC record here carries `pct=`: `evaluate_dmarc_verdict` samples a lower
//! `pct` from the clock, which would make a disposition nondeterministic.

use super::*;

use crate::adapters::email::authentication::{
    DiscoveredDmarcPolicy, DkimCheckOutcome, DkimSignatureCheck, InboundMailAuthenticator,
    MailAuthError, MailAuthVerdict, MailAuthentication, UnauthenticatedReason,
};
use crate::adapters::email::dmarc::{DmarcAlignment, DmarcVerdict, parse_dmarc_record};

/// The header fields every fixture signature covers.
const SIGNED_FIELDS: &[&str] = &["from", "to", "subject", "date", "message-id"];

/// An unsigned message from `alice@<from_domain>`, with CRLF line endings.
fn message_from(from_domain: &str) -> String {
    format!(
        "From: Alice <alice@{from_domain}>\r\n\
         To: Bot <bot@acme.com>\r\n\
         Subject: Test\r\n\
         Message-ID: <auth-1@{from_domain}>\r\n\
         Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         hello, world\r\n"
    )
}

/// `message` with a `DKIM-Signature` of each of `signing_domains` prepended
/// in turn (so the last one named is the first field), each made by the
/// fixture key over [`SIGNED_FIELDS`].
fn signed_by(message: &str, signing_domains: &[&str]) -> Vec<u8> {
    let mut raw = message.as_bytes().to_vec();
    for domain in signing_domains {
        let text = String::from_utf8(raw).expect("fixture messages are UTF-8");
        raw = sign_email_as(&text, domain, SIGNED_FIELDS, Canonicalization::Simple);
    }
    raw
}

/// Fixture DNS publishing the test key at `ahtest._domainkey.<domain>` for
/// each of `key_domains`, and each `(domain, record)` of `dmarc` at
/// `_dmarc.<domain>`. Every other name does not exist.
fn fixture_dns(key_domains: &[&str], dmarc: &[(&str, &str)]) -> StaticDkimResolver {
    let mut resolver = StaticDkimResolver::new();
    for domain in key_domains {
        resolver = resolver.with_record(
            format!("{TEST_SELECTOR}._domainkey.{domain}"),
            vec![TEST_DKIM_PUBLIC_TXT_RECORD.to_string()],
        );
    }
    for (domain, record) in dmarc {
        resolver = resolver.with_record(format!("_dmarc.{domain}"), vec![record.to_string()]);
    }
    resolver
}

/// [`InboundMailAuthenticator::authenticate`] of `raw` over `dns`.
async fn authenticate(
    raw: &[u8],
    dns: StaticDkimResolver,
) -> Result<MailAuthentication, MailAuthError> {
    InboundMailAuthenticator::new(Arc::new(dns)).authenticate(raw).await
}

/// The policy found at `_dmarc.<record_domain>` publishing `record`.
fn discovered(record_domain: &str, record: &str) -> Option<DiscoveredDmarcPolicy> {
    Some(DiscoveredDmarcPolicy {
        record_domain: record_domain.to_string(),
        policy: parse_dmarc_record(record).expect("fixture DMARC record parses"),
    })
}

/// The verdict of an unauthenticated message.
fn unauthenticated(reason: UnauthenticatedReason, disposition: DmarcVerdict) -> MailAuthVerdict {
    MailAuthVerdict::Unauthenticated {
        reason,
        disposition,
    }
}

/// `raw` with the first byte of its body changed.
fn with_body_altered(raw: &[u8]) -> Vec<u8> {
    let body_start =
        raw.windows(4).position(|w| w == b"\r\n\r\n").expect("header section ends") + 4;
    let mut altered = raw.to_vec();
    altered[body_start] ^= 0x20;
    altered
}

/// A message whose `From:` domain signs it is authenticated for that
/// domain over the whole body, with the domain's policy reported and never
/// applied: the authenticated domain is the `From:` domain, the label is
/// `authenticated`, and neither the body-length flag nor a rejection is
/// reported.
///
/// Falsifying mutations (`authentication.rs`): `authenticated_domain`
/// returning `None`, `Some("")` or `Some("xyzzy")`; `verdict_label`
/// returning `""` or `"xyzzy"`; `body_length_limited` and `dmarc_rejects`
/// returning `true`; the signature-count guard `> MAX_DKIM_SIGNATURES` as
/// `<` (one signature is too many); the passing check found with `!=`
/// instead of `==` (the message is unauthenticated).
#[tokio::test]
async fn authenticate_vouches_for_the_from_domain_of_an_aligned_passing_signature() {
    let record = "v=DMARC1; p=reject";
    let raw = signed_by(&message_from("example.com"), &["example.com"]);
    let auth = authenticate(
        &raw,
        fixture_dns(&["example.com"], &[("example.com", record)]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(
        auth,
        MailAuthentication {
            from_domain: Some("example.com".to_string()),
            dkim: vec![DkimSignatureCheck {
                domain: "example.com".to_string(),
                outcome: DkimCheckOutcome::Pass,
            }],
            dmarc_policy: discovered("example.com", record),
            alignment: DmarcAlignment::Relaxed,
            verdict: MailAuthVerdict::Authenticated {
                domain: "example.com".to_string(),
                body_length_limited: false,
            },
        }
    );
    assert_eq!(auth.authenticated_domain(), Some("example.com"));
    assert_eq!(auth.verdict_label(), "authenticated");
    assert!(!auth.body_length_limited());
    assert!(!auth.dmarc_rejects());
}

/// The aligned signing domains are checked in header order until one
/// passes: a parent domain whose signature cannot verify (its selector
/// publishes no key) is reported as failed, and the `From:` domain's own
/// signature below it still authenticates the message.
///
/// Falsifying mutation (`authentication.rs`): the loop over the aligned
/// domains stopping at the first check that does *not* pass (`passed`
/// computed with `!=`) — the message is unauthenticated.
#[tokio::test]
async fn authenticate_checks_each_aligned_signing_domain_until_one_passes() {
    let signed = signed_by(&message_from("mail.example.com"), &["mail.example.com"]);
    // A signature of `example.com` (`TEST_DOMAIN`), a parent of the `From:`
    // domain and so aligned with it, whose selector publishes no key.
    let raw = with_unverifiable_signature(&signed, "unpublished", "from");
    let auth = authenticate(&raw, fixture_dns(&["example.com", "mail.example.com"], &[]))
        .await
        .expect("no transient failure");
    let domains: Vec<&str> = auth.dkim.iter().map(|check| check.domain.as_str()).collect();
    assert_eq!(domains, ["example.com", "mail.example.com"]);
    assert!(
        matches!(auth.dkim[0].outcome, DkimCheckOutcome::Fail(_)),
        "{:?}",
        auth.dkim[0]
    );
    assert_eq!(auth.dkim[1].outcome, DkimCheckOutcome::Pass);
    assert_eq!(
        auth.verdict,
        MailAuthVerdict::Authenticated {
            domain: "mail.example.com".to_string(),
            body_length_limited: false,
        }
    );
}

/// A message with `MAX_DKIM_SIGNATURES` signatures is evaluated (positive
/// control); one with more is not — even though one of its signatures would
/// verify — and is unauthenticated with a `p=reject` lowered to quarantine
/// (the message is not dropped on signatures that were never checked).
///
/// Falsifying mutations (`authentication.rs`): the signature-count guard
/// `> MAX_DKIM_SIGNATURES` as `>=` (the message at the bound is refused) or
/// as `==` (the message over it is evaluated and passes).
#[tokio::test]
async fn authenticate_does_not_evaluate_more_than_max_dkim_signatures() {
    let record = "v=DMARC1; p=reject";
    let dns = || fixture_dns(&["example.com"], &[("example.com", record)]);
    let mut at_bound = signed_by(&message_from("example.com"), &["example.com"]);
    for i in 1..MAX_DKIM_SIGNATURES {
        at_bound = with_unverifiable_signature(&at_bound, &format!("bogus{i}"), "from");
    }
    let auth = authenticate(&at_bound, dns()).await.expect("no transient failure");
    assert_eq!(auth.authenticated_domain(), Some("example.com"), "{auth:?}");

    let over = with_unverifiable_signature(&at_bound, "bogus0", "from");
    let auth = authenticate(&over, dns()).await.expect("no transient failure");
    assert_eq!(
        auth.verdict,
        unauthenticated(
            UnauthenticatedReason::TooManyDkimSignatures,
            DmarcVerdict::Quarantine
        )
    );
    assert!(auth.dkim.is_empty(), "{:?}", auth.dkim);
}

/// An unsigned message carries the disposition its `From:` domain's own
/// record asks for — `p=`, not the `sp=` that governs subdomains — and a
/// `reject` is not lowered when nothing makes the verdict uncertain.
///
/// Falsifying mutations (`authentication.rs`): `dmarc_rejects` returning
/// `false`; the `reject` lowered whatever `uncertain` says (match guard
/// `true`); the record's domain compared with `!=` (the record at the
/// `From:` domain applies its `sp=none`).
#[tokio::test]
async fn authenticate_applies_the_from_domain_policy_to_unsigned_mail() {
    let record = "v=DMARC1; p=reject; sp=none";
    let auth = authenticate(
        message_from("example.com").as_bytes(),
        fixture_dns(&[], &[("example.com", record)]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(
        auth,
        MailAuthentication {
            from_domain: Some("example.com".to_string()),
            dkim: Vec::new(),
            dmarc_policy: discovered("example.com", record),
            alignment: DmarcAlignment::Relaxed,
            verdict: unauthenticated(UnauthenticatedReason::NoDkimSignature, DmarcVerdict::Reject),
        }
    );
    assert!(auth.dmarc_rejects());
    assert_eq!(auth.authenticated_domain(), None);
    assert_eq!(auth.verdict_label(), "unauthenticated");
}

/// When the `From:` domain publishes no record, the nearest parent's applies
/// with its `sp=` action; the walk never reaches a single-label name, so a
/// record published for a top-level domain governs nothing.
///
/// Falsifying mutations (`authentication.rs`): the parent walk's guard
/// `parent.contains('.')` as `false` (no parent is asked, the message
/// passes) or as `true` (`_dmarc.com` is asked and rejects the message);
/// the record's domain compared with `!=` (the parent's `p=none` applies).
#[tokio::test]
async fn authenticate_walks_up_to_a_parent_policy_but_not_to_a_tld() {
    let parent = "v=DMARC1; p=none; sp=reject";
    let auth = authenticate(
        message_from("mail.example.com").as_bytes(),
        fixture_dns(&[], &[("example.com", parent)]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(auth.dmarc_policy, discovered("example.com", parent));
    assert_eq!(
        auth.verdict,
        unauthenticated(UnauthenticatedReason::NoDkimSignature, DmarcVerdict::Reject)
    );

    let auth = authenticate(
        message_from("example.com").as_bytes(),
        fixture_dns(&[], &[("com", "v=DMARC1; p=reject")]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(auth.dmarc_policy, None);
    assert_eq!(
        auth.verdict,
        unauthenticated(UnauthenticatedReason::NoDkimSignature, DmarcVerdict::Pass)
    );
}

/// A signature of a subdomain of the `From:` domain (a Mailgun-style
/// `d=mg.example.com`) is not aligned here, but may be at a receiver with a
/// public-suffix list: the message is unauthenticated and its `p=reject` is
/// lowered to quarantine rather than dropping it on a guess.
///
/// Falsifying mutations (`authentication.rs`): `alignment_uncertain`
/// requiring strict alignment (`==` as `!=`) or an aligned signer (`!`
/// deleted); the `reject` never lowered (match guard `uncertain` as
/// `false`) — each drops the message.
#[tokio::test]
async fn authenticate_quarantines_rather_than_rejects_a_subdomain_signer() {
    let raw = signed_by(&message_from("example.com"), &["mg.example.com"]);
    let auth = authenticate(
        &raw,
        fixture_dns(
            &["mg.example.com"],
            &[("example.com", "v=DMARC1; p=reject")],
        ),
    )
    .await
    .expect("no transient failure");
    assert_eq!(
        auth.verdict,
        unauthenticated(
            UnauthenticatedReason::NoAlignedDkimSignature,
            DmarcVerdict::Quarantine
        )
    );
    assert!(auth.dkim.is_empty(), "{:?}", auth.dkim);
    assert!(!auth.dmarc_rejects());
}

/// A message signed only by an unrelated domain is rejected under
/// `p=reject`: the signer shares no organizational domain with the `From:`
/// domain, so nothing makes the verdict uncertain.
///
/// Falsifying mutations (`authentication.rs`): `alignment_uncertain` with
/// `||` for either `&&` (any signer, or any unaligned signer, makes it
/// uncertain); the `reject` always lowered (match guard `uncertain` as
/// `true`) — each quarantines the message.
#[tokio::test]
async fn authenticate_rejects_mail_signed_only_by_an_unrelated_domain() {
    let raw = signed_by(&message_from("example.com"), &["evil.example"]);
    let auth = authenticate(
        &raw,
        fixture_dns(&["evil.example"], &[("example.com", "v=DMARC1; p=reject")]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(
        auth.verdict,
        unauthenticated(
            UnauthenticatedReason::NoAlignedDkimSignature,
            DmarcVerdict::Reject
        )
    );
}

/// Under `adkim=s` a parent domain's signature is not aligned, and the
/// verdict is certain: the domain asked for strict alignment, which a
/// receiver with a public-suffix list applies too, so its `p=reject` stands.
///
/// Falsifying mutations (`authentication.rs`): `alignment_uncertain`
/// without its relaxed-alignment condition (`&&` as `||`) or requiring
/// strict alignment (`==` as `!=`) — the message is quarantined.
#[tokio::test]
async fn authenticate_rejects_a_parent_signer_under_strict_alignment() {
    let record = "v=DMARC1; p=reject; adkim=s";
    let raw = signed_by(&message_from("mail.example.com"), &["example.com"]);
    let auth = authenticate(
        &raw,
        fixture_dns(&["example.com"], &[("mail.example.com", record)]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(auth.alignment, DmarcAlignment::Strict);
    assert_eq!(
        auth.verdict,
        unauthenticated(
            UnauthenticatedReason::NoAlignedDkimSignature,
            DmarcVerdict::Reject
        )
    );
}

/// A message whose aligned signature no longer verifies (its body was
/// altered) is unauthenticated with the failed check reported, and its
/// `p=reject` stands: the signer is the `From:` domain itself.
///
/// Falsifying mutations (`authentication.rs`): the passing check found
/// with `!=` (the failed check authenticates the message);
/// `alignment_uncertain` counting aligned signers (`!` deleted — the
/// message is quarantined).
#[tokio::test]
async fn authenticate_reports_an_aligned_signature_that_fails() {
    let raw = with_body_altered(&signed_by(&message_from("example.com"), &["example.com"]));
    let auth = authenticate(
        &raw,
        fixture_dns(&["example.com"], &[("example.com", "v=DMARC1; p=reject")]),
    )
    .await
    .expect("no transient failure");
    assert_eq!(
        auth.verdict,
        unauthenticated(
            UnauthenticatedReason::AlignedDkimFailed,
            DmarcVerdict::Reject
        )
    );
    assert_eq!(auth.dkim.len(), 1, "{:?}", auth.dkim);
    assert_eq!(auth.dkim[0].domain, "example.com");
    assert!(
        matches!(auth.dkim[0].outcome, DkimCheckOutcome::Fail(_)),
        "{:?}",
        auth.dkim[0]
    );
}

/// A transient DNS failure fetching the aligned signature's key is a
/// `TempError` carrying the resolver's reason, so the sender retries,
/// rather than an unauthenticated message; an authenticator built with
/// `unavailable` reports every signed message that way.
///
/// Falsifying mutation (`authentication.rs`): the `TempError` arm of the
/// transient-failure search deleted — the message is reported as an
/// aligned signature that failed.
#[tokio::test]
async fn authenticate_reports_a_transient_key_lookup_failure_as_temp_error() {
    let raw = signed_by(&message_from("example.com"), &["example.com"]);
    let key = format!("{TEST_SELECTOR}._domainkey.example.com");
    let failing = fixture_dns(&[], &[]).with_transient_failure(key.clone());
    assert_eq!(
        authenticate(&raw, failing).await,
        Err(MailAuthError::TempError(format!(
            "fixture resolver failure for {key}"
        )))
    );
    let unavailable = InboundMailAuthenticator::unavailable("no resolver configured");
    assert_eq!(
        unavailable.authenticate(&raw).await,
        Err(MailAuthError::TempError(
            "no resolver configured".to_string()
        ))
    );
}
