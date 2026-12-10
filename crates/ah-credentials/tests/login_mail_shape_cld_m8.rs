// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude's real sign-in mail through the shared extraction and correlation
//! every login-mail channel uses (Cloud Sessions CLD-M8;
//! `specs/Email-Login-Link-Forwarding.md` § "Per-Provider Login Email
//! Survey" and § "Apple Mail read (CLD-M8)").
//!
//! The fixture `fixtures/claude-sign-in-mail-2026-10-20.scrubbed.eml` is a
//! real sign-in mail of 2026-10-20, taken from Apple Mail on m1-mini and
//! scrubbed there: the addresses are `account-a@example.com`, the magic
//! link's token is `S`×32 (its `:<base64 address>` part re-encoded for the
//! scrubbed address), the SendGrid click-tracking tokens are `X`s, the DKIM
//! `b=`/`bh=` values are placeholders (the `d=` and `h=` tags are real), and
//! the trace headers are dropped. Everything else — the one quoted-printable
//! `text/html` part with its `www.w3.org` namespace URL first, the fonts,
//! images, seven tracking links, and the six-digit CSS colours — is the
//! mail as received.
//!
//! No fake is used: the DKIM verdict is the caller's input to this layer
//! (`parse_inbound_email`'s `authenticated_domain`), and the verifier itself
//! is exercised over real signatures by the Apple Mail channel's tests
//! (`ah-cli/tests/apple_mail_login_cld_m8.rs`).

use ah_credentials::email_imap_source::{dkim_covers_field, parse_inbound_email};
use ah_credentials::email_link::{EmailLinkError, PendingLinkRequest, accept_for_request};
use chrono::{DateTime, Duration, TimeZone as _, Utc};
use uuid::Uuid;

const FIXTURE: &[u8] = include_bytes!("fixtures/claude-sign-in-mail-2026-10-20.scrubbed.eml");
const ACCOUNT_A: &str = "account-a@example.com";
/// The scrubbed fixture's magic link (token `S`×32, then base64 of
/// `account-a@example.com`).
const FIXTURE_LINK: &str =
    "https://claude.ai/magic-link#SSSSSSSSSSSSSSSSSSSSSSSSSSSSSSSS:YWNjb3VudC1hQGV4YW1wbGUuY29t";

fn received_at() -> DateTime<Utc> {
    // `Date: Tue, 20 Oct 2026 00:34:32 +0000`, as Mail indexed it.
    Utc.with_ymd_and_hms(2026, 10, 20, 0, 34, 36).single().expect("valid time")
}

fn request(recipient: Option<&str>) -> PendingLinkRequest {
    let issued_at = received_at() - Duration::seconds(20);
    PendingLinkRequest {
        nonce: Uuid::now_v7(),
        account: "account-a".to_string(),
        allowed_sender_domains: vec!["mail.anthropic.com".to_string()],
        subject_contains: None,
        recipient: recipient.map(str::to_string),
        issued_at,
        expires_at: issued_at + Duration::minutes(5),
    }
}

fn log(name: &str, lines: &[String]) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("ah-cld-m8-{name}-{}.log", Uuid::new_v4()));
    std::fs::write(&path, lines.join("\n")).expect("write the test log");
    path
}

/// The real mail yields exactly its magic link and no code.
///
/// Anti-vacuity: the guards below prove the fixture still has the shape that
/// broke the old extraction (its first URL is `www.w3.org`, it carries
/// click-tracking links, and six-digit runs that are CSS colours).
/// Falsifying mutations: making `extract_resolved` take the first URL again
/// yields `http://www.w3.org/1999/xhtml`; dropping the "no code beside a
/// shaped link" rule, or reading digits from markup, yields a code; both
/// fail the assertions.
#[test]
fn real_mail_shape_yields_only_the_magic_link() {
    let mut notes = Vec::new();
    let email = parse_inbound_email(
        FIXTURE,
        Some("mail.anthropic.com".to_string()),
        received_at(),
    )
    .expect("the fixture parses");

    // Anti-vacuity guards over the body the extraction sees.
    let first_url = email.body.find("http").map(|at| &email.body[at..at + 28]);
    notes.push(format!("first URL prefix: {first_url:?}"));
    assert_eq!(first_url, Some("http://www.w3.org/1999/xhtml"));
    assert_eq!(
        email.body.matches("url8792.mail.anthropic.com/ls/click").count(),
        7
    );
    assert!(
        email.body.contains("#141413"),
        "the CSS colour digits are present"
    );
    assert_eq!(email.body.matches("/magic-link#").count(), 1);

    // The signed `To:` is the account's (the signature's h= covers `to`).
    assert!(dkim_covers_field(FIXTURE, "mail.anthropic.com", "to"));
    assert_eq!(email.recipients, vec![ACCOUNT_A.to_string()]);

    let request = request(Some(ACCOUNT_A));
    let resolved = accept_for_request(&request, &email, received_at() + Duration::seconds(30))
        .expect("the account's own sign-in mail is accepted");
    notes.push(format!("resolved: {resolved:?}"));
    assert_eq!(resolved.nonce, request.nonce);
    assert_eq!(resolved.url.as_deref(), Some(FIXTURE_LINK));
    assert_eq!(resolved.code, None, "the mail carries no code");
    assert_eq!(resolved.sender_domain, "mail.anthropic.com");

    // A second, different magic link makes the mail ambiguous: neither is
    // used.
    let doubled = String::from_utf8_lossy(FIXTURE).replace(
        "</body>",
        "<a href=3D\"https://claude.ai/magic-link#TTTT:eA=3D=3D\">x</a></body>",
    );
    let email = parse_inbound_email(
        doubled.as_bytes(),
        Some("mail.anthropic.com".to_string()),
        received_at(),
    )
    .expect("parses");
    assert_eq!(
        email.body.matches("/magic-link#").count(),
        2,
        "the guard holds"
    );
    assert_eq!(
        accept_for_request(&request, &email, received_at() + Duration::seconds(30)).map(|_| ()),
        Err(EmailLinkError::NoLink)
    );
    log("real-mail-shape", &notes);
}

/// Another account's sign-in mail in the same mailbox is refused for this
/// account, and a `To:` the signature does not cover counts for nothing.
///
/// Negative control: the same mail is accepted for the request it is
/// addressed to. Falsifying mutation: dropping the recipient check in
/// `correlate` accepts it for account B.
#[test]
fn mail_addressed_to_another_account_is_refused_by_correlation() {
    let email = parse_inbound_email(
        FIXTURE,
        Some("mail.anthropic.com".to_string()),
        received_at(),
    )
    .expect("parses");
    let now = received_at() + Duration::seconds(30);
    assert!(accept_for_request(&request(Some(ACCOUNT_A)), &email, now).is_ok());
    assert_eq!(
        accept_for_request(&request(Some("account-b@example.com")), &email, now).map(|_| ()),
        Err(EmailLinkError::WrongRecipient)
    );
    // The recipient matches whatever its case.
    assert!(accept_for_request(&request(Some("Account-A@Example.COM")), &email, now).is_ok());

    // A signature whose h= leaves `to` out: the `To:` is not trusted, so a
    // recipient-scoped login takes nothing.
    let unsigned_to = String::from_utf8_lossy(FIXTURE)
        .replace("reply-to:to:cc:", "reply-to:cc:")
        .replace("subject:to;", "subject;");
    assert!(!dkim_covers_field(
        unsigned_to.as_bytes(),
        "mail.anthropic.com",
        "to"
    ));
    let email = parse_inbound_email(
        unsigned_to.as_bytes(),
        Some("mail.anthropic.com".to_string()),
        received_at(),
    )
    .expect("parses");
    assert!(email.recipients.is_empty());
    assert_eq!(
        accept_for_request(&request(Some(ACCOUNT_A)), &email, now).map(|_| ()),
        Err(EmailLinkError::WrongRecipient)
    );
    // Unscoped (the login mailboxes, whose inbound address names the
    // account) it is still the login's mail.
    assert!(accept_for_request(&request(None), &email, now).is_ok());
}

/// A code is read from the visible text only, and never beside a shaped
/// link: the footer's and styles' digits are not codes.
#[test]
fn codes_come_from_visible_text_only() {
    let html = |text: &str| {
        format!(
            "From: Anthropic <no-reply@mail.anthropic.com>\r\nTo: {ACCOUNT_A}\r\n\
             Subject: Sign in\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
             <html><head><style>p {{ color: #141414; }}</style></head>\
             <body style=\"width:600000px\"><p>{text}</p></body></html>\r\n"
        )
    };
    let email = |raw: &str| {
        parse_inbound_email(
            raw.as_bytes(),
            Some("mail.anthropic.com".into()),
            received_at(),
        )
        .expect("parses")
    };
    let now = received_at() + Duration::seconds(30);
    // Code-only mail: the visible code is taken.
    let resolved = accept_for_request(
        &request(None),
        &email(&html("Your verification code is 482913.")),
        now,
    )
    .expect("a visible code");
    assert_eq!(resolved.code.as_deref(), Some("482913"));
    assert_eq!(resolved.url, None);
    // Only markup digits: nothing to take.
    assert_eq!(
        accept_for_request(&request(None), &email(&html("Sign in to Claude")), now).map(|_| ()),
        Err(EmailLinkError::NoLink)
    );
}
