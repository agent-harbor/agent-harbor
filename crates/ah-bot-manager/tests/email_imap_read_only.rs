// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The read-only IMAP surface of the opt-in IMAP-read fallback
//! (`specs/Email-Login-Link-Forwarding.md` § 6, "Opt-in IMAP read";
//! Credential-Automation M23 part T2C): `ImapEndpoint::examine`,
//! `ImapMailboxSession::search_uids` and `ImapMailboxSession::fetch_peek`.
//!
//! # Fakes
//!
//! * **The IMAP server** is the embedded fake-IMAP listener the server's
//!   inbound-email tests use (`ah-rest-server/tests/email_fixtures/fake_imap.rs`,
//!   included by path). A real IMAP server would need a provider account or a
//!   mail server installed on the host; the fake speaks the IMAP4rev1 subset
//!   the client sends over a real loopback socket and keeps the command log
//!   these tests assert on (which commands were sent, which UIDs fetched,
//!   whether any flag changed), which a real server does not expose.
//!
//! Every fixture value is invented.

#[path = "../../ah-rest-server/tests/email_fixtures/fake_imap.rs"]
mod fake_imap;

use ah_bot_manager::adapters::email::imap::{ImapEndpoint, MailboxAccess, SearchCriteria};
use chrono::{Duration, Utc};
use fake_imap::FakeImapServer;

const USER: &str = "alice@mail.example.test";
const PASSWORD: &str = "fixture-app-password";

fn mail(from: &str, subject: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: alice@mail.example.test\r\nSubject: {subject}\r\n\
         Date: Tue, 20 Oct 2026 09:00:00 +0000\r\n\r\nbody of {subject}\r\n"
    )
    .into_bytes()
}

fn endpoint(port: u16, folder: &str) -> ImapEndpoint {
    ImapEndpoint {
        host: "127.0.0.1".to_string(),
        port,
        tls: None,
        username: USER.to_string(),
        password: zeroize::Zeroizing::new(PASSWORD.to_string()),
        mailbox: folder.to_string(),
    }
}

/// EXAMINE opens the folder read-only; the scoped search returns only the
/// sender's recent mail; BODY.PEEK[] fetches exactly the UIDs asked for with
/// their INTERNALDATE; no flag changes, and marking is refused.
#[tokio::test]
async fn test_imap_examine_search_and_peek_are_read_only_and_scoped() {
    let server = FakeImapServer::start(USER, PASSWORD).await;
    let now = Utc::now();
    let unrelated = server.state.inject_message(&mail("bob@friends.example.test", "lunch"));
    let login = server.state.inject_message(&mail(
        "Anthropic <no-reply@mail.anthropic.com>",
        "Sign in to Claude",
    ));
    let old = server.state.inject_message_at(
        "INBOX",
        &mail("no-reply@mail.anthropic.com", "old sign-in"),
        now - Duration::days(5),
    );
    let spam = server.state.inject_message_at(
        "Spam",
        &mail("no-reply@mail.anthropic.com", "sign-in in spam"),
        now,
    );

    let mut session = endpoint(server.port, "INBOX").examine().await.expect("examine");
    assert_eq!(session.access(), MailboxAccess::ReadOnly);
    let since = (now - Duration::days(1)).date_naive();
    let criteria = SearchCriteria::since_from(since, "mail.anthropic.com").expect("criteria");
    let uids = session.search_uids(&criteria).await.expect("search");
    assert_eq!(uids, vec![login], "neither the unrelated nor the old mail");
    let fetched = session.fetch_peek(&uids).await.expect("fetch");
    assert_eq!(fetched.len(), 1);
    assert_eq!(fetched[0].uid, login);
    assert!(fetched[0].internal_date.is_some_and(|d| (d - now).num_seconds().abs() < 5));
    assert!(String::from_utf8_lossy(&fetched[0].raw).contains("Sign in to Claude"));
    assert!(
        session.mark_seen(login).await.is_err(),
        "EXAMINE refuses marking"
    );
    session.logout().await;

    let mut spam_session = endpoint(server.port, "Spam").examine().await.expect("examine spam");
    assert_eq!(
        spam_session.search_uids(&criteria).await.expect("search"),
        vec![spam]
    );
    spam_session.logout().await;

    for uid in [unrelated, login, old, spam] {
        assert!(!server.state.is_seen(uid), "UID {uid} kept its flags");
    }
    let lines: Vec<String> = server.state.commands().into_iter().map(|c| c.line).collect();
    let verbs: Vec<String> = lines
        .iter()
        .map(|l| l.split_whitespace().skip(1).take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert!(
        verbs.iter().all(|v| !v.starts_with("SELECT") && !v.contains("STORE")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("EXAMINE \"INBOX\"") || l.contains("EXAMINE INBOX"))
    );
    let searches: Vec<&String> = lines.iter().filter(|l| l.contains("UID SEARCH")).collect();
    assert_eq!(searches.len(), 2, "{lines:?}");
    assert!(searches.iter().all(|l| l.ends_with("FROM \"mail.anthropic.com\"")));
    let fetches: Vec<&String> = lines.iter().filter(|l| l.contains("UID FETCH")).collect();
    assert_eq!(
        fetches,
        vec![&format!(
            "{} UID FETCH {login} (UID INTERNALDATE BODY.PEEK[])",
            fetches[0].split_whitespace().next().unwrap_or("")
        )]
    );
    assert!(
        lines.iter().all(|l| !l.contains(PASSWORD)),
        "the password is not logged"
    );

    // The credential check logs in and out and opens nothing.
    endpoint(server.port, "INBOX").validate().await.expect("validate");
    let mut wrong = endpoint(server.port, "INBOX");
    wrong.password = zeroize::Zeroizing::new("wrong".to_string());
    assert!(wrong.validate().await.is_err());
}
