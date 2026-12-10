// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the e-mail history adapters (Gmail's API and IMAP), end to end into
//! the real history store.
//!
//! Mock justification: there is no mailbox a test may use (no live account,
//! no network). The adapters' paging, threading and extraction run against
//! `MockGmailApi` and `MockImapApi`, the deterministic recording doubles of
//! the adapter contract (`specs/External-Conversation-Routing.md` §
//! "Adapter Mock impl contract"). The real Gmail client runs against a
//! loopback `wiremock` server answering in the REST API's documented shapes
//! (<https://developers.google.com/gmail/api/reference/rest>), and the real
//! IMAP client (`async-imap`) against a scripted loopback IMAP server that
//! speaks the RFC 9051 responses the client parses, over plaintext, which
//! the configuration allows only to loopback. The messages are real RFC 5322
//! text parsed by the real MIME parser. Every address, message and token is
//! an invented fixture.

mod support;

use std::sync::Arc;

use ah_config_types::data_sources::history_accounts::{ImapAccount, ImapSecurity};
use ah_domain_types::conversation::{EMAIL_SOURCE, HistoryAuthorRole};
use ah_history_adapters::doubles::gmail::{GmailCall, MockGmailApi};
use ah_history_adapters::doubles::imap::{ImapCall, MockImapApi};
use ah_history_adapters::email::gmail::{GmailAdapter, RealGmailApi, access_token};
use ah_history_adapters::email::imap::{ImapAdapter, RealImapApi};
use ah_history_adapters::{AdapterError, RecordingSleeper, Secret};
use ah_local_db::history::{HistoryAdapter as _, HistoryStore as _, sync_adapter};
use base64::Engine as _;
use support::{StoreFixture, every_source, find, partition, transcripts};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use wiremock::matchers::{body_string_contains, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SELF: &str = "fixture.self@mail.example";

fn mail(id: &str, parent: Option<&str>, from: &str, date: &str, body: &str) -> String {
    let threading = match parent {
        Some(parent) => {
            format!("In-Reply-To: <{parent}>\r\nReferences: <root@mail.example> <{parent}>\r\n")
        }
        None => String::new(),
    };
    format!(
        "Message-ID: <{id}>\r\n{threading}From: {from}\r\nTo: Fixture Self <{SELF}>\r\n\
         Subject: Re: Heron budget\r\nDate: {date}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
}

fn root_mail() -> String {
    format!(
        "Message-ID: <root@mail.example>\r\nFrom: Fixture Bea <bea@mail.example>\r\n\
         To: {SELF}\r\nSubject: Heron budget\r\nDate: Tue, 20 Oct 2026 08:00:00 +0000\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/html\r\n\r\n<p>The <b>heron</b> budget, see attached.</p>\r\n\
         --b\r\nContent-Type: text/csv; name=\"budget.csv\"\r\nContent-Disposition: attachment; filename=\"budget.csv\"\r\n\r\n\
         item,cost\r\nkestrel nets,40\r\n--b--\r\n"
    )
}

fn mailbox() -> MockGmailApi {
    MockGmailApi::new(SELF)
        .with_message("t-heron", "m1", 1_792_483_200, &root_mail())
        .with_message(
            "t-heron",
            "m2",
            1_792_486_800,
            &mail(
                "reply@mail.example",
                Some("root@mail.example"),
                &format!("Fixture Self <{SELF}>"),
                "Tue, 20 Oct 2026 09:00:00 +0000",
                "Approved.",
            ),
        )
        .with_message(
            "t-other",
            "m3",
            1_792_490_400,
            &mail(
                "other@mail.example",
                None,
                "Fixture Ada <ada@mail.example>",
                "Tue, 20 Oct 2026 10:00:00 +0000",
                "An unrelated note.",
            ),
        )
}

/// Gmail: one thread per page, resumed from the cursor after a reopen; the
/// thread's HTML body is Markdown, its reply threads under its parent and is
/// the user's own, the CSV attachment's text is kept and searchable, and the
/// partition is the mailbox address. A later pass lists only threads after
/// the newest message seen.
#[tokio::test]
async fn gmail_threads_page_resume_and_extract() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = GmailAdapter::connect(mailbox(), Some(SELF)).await.expect("connect");
    assert_eq!(adapter.partition(), Some("gmail:fixture.self@mail.example"));
    let cursor = sync_adapter(&store, &adapter, 1).await.expect("page 1");
    assert!(!cursor.complete);
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let all = transcripts(&store, &partition("gmail:fixture.self@mail.example")).await;
    assert_eq!(all.len(), 2);
    let thread = find(&all, "t-heron");
    assert_eq!(thread.conversation.source, EMAIL_SOURCE);
    assert_eq!(thread.conversation.title, "Heron budget");
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(
        thread.messages[0].message.body,
        "**Heron budget**\n\nThe **heron** budget, see attached."
    );
    assert_eq!(
        thread.messages[0].message.author_display.as_deref(),
        Some("Fixture Bea")
    );
    assert_eq!(
        thread.messages[0].attachments[0].extracted_text.as_deref(),
        Some("item,cost\nkestrel nets,40")
    );
    assert_eq!(thread.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(
        thread.messages[1].reply_to.as_deref(),
        Some("root@mail.example")
    );
    assert_eq!(
        thread.conversation.url.as_deref(),
        Some("https://mail.google.com/mail/u/0/#all/t-heron")
    );
    let query = ah_local_db::history::query::HistoryQuery::parse("\"kestrel nets\"").expect("q");
    let hits = store
        .search(
            &query,
            &every_source(),
            5,
            &ah_local_db::history::Unfiltered,
        )
        .await
        .expect("search");
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(
        hits.hits[0].conversation.platform_conversation_id.as_deref(),
        Some("t-heron")
    );

    store
        .reopen_sync_cursor(EMAIL_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("incremental");
    let queries: Vec<Option<String>> = adapter_calls(&adapter)
        .into_iter()
        .filter_map(|call| match call {
            GmailCall::Threads { query, .. } => Some(query),
            _ => None,
        })
        .collect();
    assert_eq!(
        queries.last().cloned().flatten().as_deref(),
        Some("after:1792490400")
    );
}

fn adapter_calls(adapter: &GmailAdapter<MockGmailApi>) -> Vec<GmailCall> {
    adapter.api().calls()
}

/// A refused credential is an authentication failure before anything is
/// read; a mailbox pinned to another address is refused.
#[tokio::test]
async fn gmail_refusals_are_reported() {
    let error = GmailAdapter::connect(mailbox().refusing_credentials(), None)
        .await
        .expect_err("refused");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
    let error = GmailAdapter::connect(mailbox(), Some("someone.else@mail.example"))
        .await
        .expect_err("pinned elsewhere");
    assert!(
        matches!(error, AdapterError::AccountMismatch { .. }),
        "{error}"
    );
}

/// The real Gmail client: a refresh token is exchanged at the token
/// endpoint (and a refused one is an auth failure that never repeats the
/// secret), the access token is the bearer, `format=raw` base64url is
/// decoded, and a `401` is an auth failure.
#[tokio::test]
async fn the_real_gmail_client_speaks_the_rest_api() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("grant_type=refresh_token"))
        .and(body_string_contains("refresh_token=fixture-refresh-good"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "ya29.fixture-access", "expires_in": 3599, "token_type": "Bearer"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": "invalid_grant", "error_description": "Bad Request"
        })))
        .mount(&server)
        .await;
    let auth = "Bearer ya29.fixture-access";
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/profile"))
        .and(header("authorization", auth))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "emailAddress": "Fixture.Self@mail.example", "messagesTotal": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/threads"))
        .and(header("authorization", auth))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "threads": [{"id": "t-heron"}], "resultSizeEstimate": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/threads/t-heron"))
        .and(query_param("format", "minimal"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "t-heron", "messages": [{"id": "m1", "internalDate": "1792483200000"}]
        })))
        .mount(&server)
        .await;
    let raw = base64::engine::general_purpose::URL_SAFE.encode(root_mail());
    Mock::given(method("GET"))
        .and(path("/gmail/v1/users/me/messages/m1"))
        .and(query_param("format", "raw"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "m1", "threadId": "t-heron", "raw": raw
        })))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let refresh = |token: &str| {
        Secret::new(
            serde_json::json!({
                "client_id": "fixture-client", "client_secret": "fixture-client-secret",
                "refresh_token": token, "token_uri": format!("{}/token", server.uri())
            })
            .to_string(),
        )
    };
    let access = access_token(refresh("fixture-refresh-good"), sleeper.clone())
        .await
        .expect("exchange");
    assert_eq!(access.expose(), "ya29.fixture-access");
    let error = access_token(refresh("fixture-refresh-revoked"), sleeper.clone())
        .await
        .expect_err("revoked");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
    assert!(!error.to_string().contains("fixture-refresh-revoked"));
    assert!(!error.to_string().contains("fixture-client-secret"));

    let api = RealGmailApi::new(&server.uri(), access, sleeper.clone()).expect("client");
    let adapter = GmailAdapter::connect(api, None).await.expect("connect");
    assert_eq!(adapter.partition(), Some("gmail:fixture.self@mail.example"));
    let page = adapter.page(None).await.expect("page");
    assert!(page.complete);
    assert_eq!(
        page.conversations[0].messages[0].message.platform_message_id,
        "root@mail.example"
    );

    let denied = MockServer::start().await;
    Mock::given(path("/gmail/v1/users/me/profile"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"code": 401, "message": "Request had invalid authentication credentials."}
        })))
        .mount(&denied)
        .await;
    let api =
        RealGmailApi::new(&denied.uri(), Secret::new("ya29.expired"), sleeper).expect("client");
    let error = GmailAdapter::connect(api, None).await.expect_err("401");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
}

fn imap_server() -> ImapAccount {
    ImapAccount {
        host: "127.0.0.1".to_string(),
        port: 0,
        security: ImapSecurity::None,
        username: SELF.to_string(),
        mailboxes: vec!["INBOX".to_string(), "Sent".to_string()],
    }
}

/// IMAP: pages of messages per mailbox, resumed by UID after a reopen; a
/// reply in `Sent` joins its thread from `INBOX`; a changed `UIDVALIDITY`
/// reads the mailbox again without duplicating anything; the next pass
/// asks only for UIDs after the last read.
#[tokio::test]
async fn imap_pages_by_uid_and_survives_a_uidvalidity_change() {
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let api = MockImapApi::new()
        .with_message("INBOX", 4, &root_mail())
        .with_message(
            "INBOX",
            9,
            &mail(
                "other@mail.example",
                None,
                "Fixture Ada <ada@mail.example>",
                "Tue, 20 Oct 2026 10:00:00 +0000",
                "An unrelated note.",
            ),
        )
        .with_message(
            "Sent",
            2,
            &mail(
                "reply@mail.example",
                Some("root@mail.example"),
                &format!("Fixture Self <{SELF}>"),
                "Tue, 20 Oct 2026 09:00:00 +0000",
                "Approved.",
            ),
        );
    let adapter = ImapAdapter::new(api, &imap_server(), None).expect("adapter").with_per_page(1);
    assert_eq!(adapter.partition(), Some("imap:fixture.self@mail.example"));
    sync_adapter(&store, &adapter, 2).await.expect("two pages");
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let all = transcripts(&store, &every_source()).await;
    let thread = find(&all, "root@mail.example");
    assert_eq!(thread.messages.len(), 2, "the Sent reply joined its thread");
    assert_eq!(thread.messages[1].role, HistoryAuthorRole::SelfUser);
    let fetched: Vec<u32> = adapter
        .api()
        .calls()
        .into_iter()
        .filter_map(|c| match c {
            ImapCall::Fetch(uid) => Some(uid),
            _ => None,
        })
        .collect();
    assert_eq!(fetched, [4, 9, 2], "each message fetched once, in pages");

    adapter.api().set_uid_validity("INBOX", 77);
    store
        .reopen_sync_cursor(EMAIL_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("re-read");
    let searches: Vec<ImapCall> = adapter
        .api()
        .calls()
        .into_iter()
        .filter(|c| matches!(c, ImapCall::Search(_)))
        .collect();
    assert!(
        searches.contains(&ImapCall::Search(0)),
        "INBOX read again from the start"
    );
    assert!(
        searches.ends_with(&[ImapCall::Search(2)]),
        "Sent continued after UID 2"
    );
    let all = transcripts(&store, &every_source()).await;
    assert_eq!(
        find(&all, "root@mail.example").messages.len(),
        2,
        "nothing duplicated"
    );
}

/// What the scripted loopback IMAP server received and sent.
#[derive(Debug, Default)]
struct ImapLog {
    /// Each command line after `LOGIN` (which carries the password).
    commands: Vec<String>,
    /// The size of each message literal it sent, in order.
    literals: Vec<usize>,
}

/// A scripted loopback IMAP server: the greeting, `LOGIN` (accepting one
/// password), `EXAMINE`, `UID SEARCH`, `UID FETCH` and `LOGOUT`, in the
/// response forms of RFC 9051 §§ 7.1, 7.3.1, 7.4.2, 7.5.2.
async fn fake_imap(password: &'static str, messages: Vec<(u32, String)>) -> u16 {
    scripted_imap(password, messages).await.0
}

/// [`fake_imap`], also answering `RFC822.SIZE` and the partial fetch
/// `BODY.PEEK[]<0.N>` (RFC 9051 § 6.4.5: the first `N` octets, returned as
/// `BODY[]<0>`), and recording what it received and sent.
async fn scripted_imap(
    password: &'static str,
    messages: Vec<(u32, String)>,
) -> (u16, Arc<std::sync::Mutex<ImapLog>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let log = Arc::new(std::sync::Mutex::new(ImapLog::default()));
    let messages = Arc::new(messages);
    let server_log = Arc::clone(&log);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let messages = Arc::clone(&messages);
            let log = Arc::clone(&server_log);
            tokio::spawn(async move {
                let (read, mut write) = socket.into_split();
                let mut lines = BufReader::new(read).lines();
                let _ = write.write_all(b"* OK [CAPABILITY IMAP4rev1] fixture ready\r\n").await;
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut parts = line.splitn(3, ' ');
                    let tag = parts.next().unwrap_or("*").to_string();
                    let command = parts.next().unwrap_or("").to_ascii_uppercase();
                    let rest = parts.next().unwrap_or("").to_string();
                    if command != "LOGIN" {
                        log.lock().expect("log").commands.push(format!("{command} {rest}"));
                    }
                    let reply = match command.as_str() {
                        "LOGIN" if rest.contains(password) => {
                            format!("{tag} OK LOGIN completed\r\n")
                        }
                        "LOGIN" => {
                            format!("{tag} NO [AUTHENTICATIONFAILED] Invalid credentials\r\n")
                        }
                        "EXAMINE" => format!(
                            "* {} EXISTS\r\n* OK [UIDVALIDITY 7] UIDs valid\r\n{tag} OK [READ-ONLY] EXAMINE completed\r\n",
                            messages.len()
                        ),
                        "UID" if rest.to_ascii_uppercase().starts_with("SEARCH") => {
                            let uids: Vec<String> =
                                messages.iter().map(|(u, _)| u.to_string()).collect();
                            format!(
                                "* SEARCH {}\r\n{tag} OK SEARCH completed\r\n",
                                uids.join(" ")
                            )
                        }
                        "UID" if rest.to_ascii_uppercase().starts_with("FETCH") => {
                            let items = rest.to_ascii_uppercase();
                            let set = rest.split_whitespace().nth(1).unwrap_or("");
                            let wanted: Vec<u32> =
                                set.split(',').filter_map(|u| u.parse().ok()).collect();
                            // `BODY.PEEK[]<0.N>`: the first N octets.
                            let partial: Option<usize> = items
                                .split_once("BODY.PEEK[]<0.")
                                .and_then(|(_, tail)| tail.split_once('>'))
                                .and_then(|(n, _)| n.parse().ok());
                            let mut out = String::new();
                            for (seq, (uid, raw)) in messages.iter().enumerate() {
                                if !wanted.contains(uid) {
                                    continue;
                                }
                                let mut attributes = format!("UID {uid}");
                                if items.contains("RFC822.SIZE") {
                                    attributes.push_str(&format!(" RFC822.SIZE {}", raw.len()));
                                }
                                let literal = if let Some(n) = partial {
                                    attributes.push_str(" BODY[]<0>");
                                    Some(&raw[..n.min(raw.len())])
                                } else if items.contains("BODY.PEEK[]") {
                                    attributes.push_str(" BODY[]");
                                    Some(raw.as_str())
                                } else {
                                    None
                                };
                                match literal {
                                    Some(literal) => {
                                        log.lock().expect("log").literals.push(literal.len());
                                        out.push_str(&format!(
                                            "* {} FETCH ({attributes} {{{}}}\r\n{literal})\r\n",
                                            seq + 1,
                                            literal.len()
                                        ));
                                    }
                                    None => out.push_str(&format!(
                                        "* {} FETCH ({attributes})\r\n",
                                        seq + 1
                                    )),
                                }
                            }
                            out.push_str(&format!("{tag} OK FETCH completed\r\n"));
                            out
                        }
                        "LOGOUT" => format!("* BYE fixture\r\n{tag} OK LOGOUT completed\r\n"),
                        _ => format!("{tag} BAD unknown command\r\n"),
                    };
                    if write.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, log)
}

/// The real IMAP client against a loopback server: it logs in, examines,
/// searches and fetches, and the messages are threaded; a wrong password is
/// an authentication failure that does not carry the password.
#[tokio::test]
async fn the_real_imap_client_reads_a_mailbox() {
    let port = fake_imap("fixture-imap-password", vec![(4, root_mail())]).await;
    let server = ImapAccount {
        port,
        mailboxes: vec!["INBOX".to_string()],
        ..imap_server()
    };
    let api = RealImapApi::new(server.clone(), Secret::new("fixture-imap-password"));
    let adapter = ImapAdapter::new(api, &server, None).expect("adapter");
    let page = adapter.page(None).await.expect("page");
    assert!(page.complete);
    assert_eq!(page.conversations.len(), 1);
    assert_eq!(page.conversations[0].conversation.title, "Heron budget");
    assert_eq!(
        page.conversations[0].messages[0].attachments[0].name,
        "budget.csv"
    );

    let api = RealImapApi::new(server.clone(), Secret::new("not-the-password"));
    let adapter = ImapAdapter::new(api, &server, None).expect("adapter");
    let error = adapter.page(None).await.expect_err("refused");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
    assert!(!error.to_string().contains("not-the-password"));
}

/// The real IMAP client never asks for a message whole before it knows its
/// size: it fetches the page's `RFC822.SIZE`s first, in one command, then
/// each message in a command of its own, a message within the bound whole
/// (`BODY.PEEK[]`) and one above it only up to the bound
/// (`BODY.PEEK[]<0.N>`), so a server holding a message larger than
/// `MAX_MESSAGE_BYTES` never sends more than the bound for it; the message
/// is still threaded by its headers, and its body says it was read in part.
#[tokio::test]
async fn the_real_imap_client_never_fetches_a_message_above_the_bound_whole() {
    use ah_history_adapters::email::MAX_MESSAGE_BYTES;
    use ah_history_adapters::email::imap::partial_note;
    // An oversized literal: its headers, then a body that takes it past the
    // bound.
    let mut oversized = mail(
        "huge@mail.example",
        None,
        "Fixture Ada <ada@mail.example>",
        "Tue, 20 Oct 2026 11:00:00 +0000",
        "The heron survey scans.",
    );
    let line = format!("{}\r\n", "x".repeat(76));
    oversized.push_str(&line.repeat(MAX_MESSAGE_BYTES / line.len() + 1024));
    assert!(oversized.len() > MAX_MESSAGE_BYTES);
    let oversized_size = u32::try_from(oversized.len()).expect("size");
    let (port, log) = scripted_imap(
        "fixture-imap-password",
        vec![(4, root_mail()), (5, oversized)],
    )
    .await;
    let server = ImapAccount {
        port,
        mailboxes: vec!["INBOX".to_string()],
        ..imap_server()
    };
    let api = RealImapApi::new(server.clone(), Secret::new("fixture-imap-password"));
    let adapter = ImapAdapter::new(api, &server, None).expect("adapter");
    let page = adapter.page(None).await.expect("page");
    assert!(page.complete);

    let log = log.lock().expect("log");
    let fetches: Vec<&String> = log
        .commands
        .iter()
        .filter(|c| c.to_ascii_uppercase().starts_with("UID FETCH"))
        .collect();
    for fetch in fetches.iter().filter(|c| c.contains("BODY")) {
        let set = fetch.split_whitespace().nth(2).unwrap_or("");
        assert!(
            set.parse::<u32>().is_ok(),
            "each body is fetched in a command of its own: {fetch}"
        );
    }
    let sizing: Vec<usize> = fetches
        .iter()
        .enumerate()
        .filter(|(_, c)| c.contains("RFC822.SIZE"))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        sizing.len(),
        1,
        "the page's sizes come in one command: {fetches:?}"
    );
    let sized = sizing[0];
    assert!(
        fetches[sized].starts_with("UID FETCH 4,5 ") && !fetches[sized].contains("BODY"),
        "the size command names the whole page and fetches no body: {fetches:?}"
    );
    let whole = |uid: u32| {
        fetches
            .iter()
            .position(|c| c.starts_with(&format!("UID FETCH {uid} ")) && c.contains("BODY.PEEK[])"))
    };
    let partial = |uid: u32| {
        fetches.iter().position(|c| {
            c.starts_with(&format!("UID FETCH {uid} "))
                && c.contains(&format!("BODY.PEEK[]<0.{MAX_MESSAGE_BYTES}>"))
        })
    };
    assert!(
        whole(4).is_some_and(|body| body > sized),
        "the message within the bound is fetched whole, after its size: {fetches:?}"
    );
    assert_eq!(
        whole(5),
        None,
        "the message above the bound is never fetched whole: {fetches:?}"
    );
    assert!(
        partial(5).is_some_and(|body| body > sized),
        "the message above the bound is fetched up to the bound: {fetches:?}"
    );
    assert!(
        log.literals.iter().all(|sent| *sent <= MAX_MESSAGE_BYTES),
        "no literal above the bound was sent: {:?}",
        log.literals
    );

    let titles: Vec<&str> =
        page.conversations.iter().map(|c| c.conversation.title.as_str()).collect();
    assert_eq!(page.conversations.len(), 2, "both threads: {titles:?}");
    let huge = page
        .conversations
        .iter()
        .find(|c| c.messages[0].message.body.contains("heron survey"))
        .expect("the oversized message is threaded by its headers");
    assert_eq!(huge.conversation.title, "Heron budget");
    assert!(
        huge.messages[0]
            .message
            .body
            .find(&partial_note(oversized_size))
            .is_some_and(|note| huge.messages[0].message.body.find("heron survey") > Some(note)),
        "a message read in part says so before its text: {:?}",
        huge.messages[0].message.body.get(..200)
    );
    let whole_message = page
        .conversations
        .iter()
        .find(|c| c.conversation.id != huge.conversation.id)
        .expect("the message within the bound");
    assert!(
        !whole_message.messages[0].message.body.contains("were read."),
        "a message read whole carries no note: {}",
        whole_message.messages[0].message.body
    );
}

fn at(seconds: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(seconds, 0).expect("time")
}

/// Outlook (MockOutlookApi): one message per page, resumed after a reopen;
/// threads by Graph's conversation id (a reply and its parent together); the
/// partition is the user's Graph id, labelled with the address; the next
/// pass lists only messages received after the newest seen.
#[tokio::test]
async fn outlook_messages_page_resume_and_thread() {
    use ah_history_adapters::doubles::outlook::{MockOutlookApi, OutlookCall};
    use ah_history_adapters::email::outlook::OutlookAdapter;
    let api = MockOutlookApi::new("00000000-0000-4000-8000-00000000f1c5", SELF)
        .with_message("AAMk-1", "conv-heron", at(1_792_483_200), &root_mail())
        .with_message(
            "AAMk-2",
            "conv-heron",
            at(1_792_486_800),
            &mail(
                "reply@mail.example",
                Some("root@mail.example"),
                &format!("Fixture Self <{SELF}>"),
                "Tue, 20 Oct 2026 09:00:00 +0000",
                "Approved.",
            ),
        );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let adapter = OutlookAdapter::connect(api, Some(SELF)).await.expect("connect");
    assert_eq!(
        adapter.partition(),
        Some("outlook:00000000-0000-4000-8000-00000000f1c5")
    );
    sync_adapter(&store, &adapter, 1).await.expect("page 1");
    drop(store);
    let store = fixture.open().await;
    let cursor = sync_adapter(&store, &adapter, 10).await.expect("resume");
    assert!(cursor.complete);
    let all = transcripts(&store, &every_source()).await;
    let thread = find(&all, "conv-heron");
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(thread.messages[1].role, HistoryAuthorRole::SelfUser);
    assert_eq!(
        thread.messages[1].reply_to.as_deref(),
        Some("root@mail.example")
    );
    store
        .reopen_sync_cursor(EMAIL_SOURCE, adapter.partition())
        .await
        .expect("reopen");
    sync_adapter(&store, &adapter, 10).await.expect("incremental");
    let last = adapter.api().calls().into_iter().rev().find_map(|c| match c {
        OutlookCall::Messages {
            after,
            next_link: None,
        } => Some(after),
        _ => None,
    });
    assert_eq!(last, Some(Some(at(1_792_486_800))));
    let mimes = adapter
        .api()
        .calls()
        .into_iter()
        .filter(|c| matches!(c, OutlookCall::Mime(_)))
        .count();
    assert_eq!(mimes, 2, "each message read once");
}

/// The real Graph client: the bearer token, `$select`/`$orderby`, the
/// `@odata.nextLink` followed on Graph's host, the MIME `$value` read, a 429
/// with `Retry-After` retried, and a `401` an auth failure.
#[tokio::test]
async fn the_real_outlook_client_speaks_graph() {
    use ah_history_adapters::email::outlook::{OutlookAdapter, RealOutlookApi};
    let server = MockServer::start().await;
    let auth = "Bearer fixture-graph-token";
    Mock::given(method("GET"))
        .and(path("/v1.0/me"))
        .and(header("authorization", auth))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "00000000-0000-4000-8000-00000000f1c5", "mail": "Fixture.Self@mail.example"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/messages"))
        .and(query_param("skip", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"value": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/messages"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "4"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/messages"))
        .and(query_param("$orderby", "receivedDateTime asc"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "value": [{"id": "AAMk-1", "conversationId": "conv-heron",
                       "receivedDateTime": "2026-10-20T08:00:00Z"}],
            "@odata.nextLink": format!("{}/v1.0/me/messages?skip=1", server.uri())
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/messages/AAMk-1/$value"))
        .respond_with(ResponseTemplate::new(200).set_body_string(root_mail()))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    let api = RealOutlookApi::new(
        &format!("{}/v1.0", server.uri()),
        Secret::new("fixture-graph-token"),
        sleeper.clone(),
    )
    .expect("client");
    let adapter = OutlookAdapter::connect(api, None).await.expect("connect");
    let first = adapter.page(None).await.expect("page 1");
    assert!(!first.complete);
    assert_eq!(sleeper.waits(), [std::time::Duration::from_secs(4)]);
    assert_eq!(first.conversations[0].conversation.title, "Heron budget");
    let second = adapter.page(first.next_position.as_deref()).await.expect("page 2");
    assert!(second.complete);

    let denied = MockServer::start().await;
    Mock::given(path("/v1.0/me"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": {"code": "InvalidAuthenticationToken", "message": "Access token has expired."}
        })))
        .mount(&denied)
        .await;
    let api = RealOutlookApi::new(
        &format!("{}/v1.0", denied.uri()),
        Secret::new("expired"),
        sleeper,
    )
    .expect("client");
    let error = OutlookAdapter::connect(api, None).await.expect_err("401");
    assert!(matches!(error, AdapterError::Auth { .. }), "{error}");
}

/// A message's `Date` header is its sender's: one dated far in the future
/// must not become the incremental mark, or every later pass would ask Gmail
/// only for mail after that date and the mailbox would never sync again. The
/// mark is Gmail's receive time (`internalDate`), so the next pass still
/// lists a thread that arrives later.
#[tokio::test]
async fn a_future_dated_message_does_not_stop_incremental_gmail_syncs() {
    let spoofed = mail(
        "far-future@mail.example",
        None,
        "Fixture Spammer <spam@mail.example>",
        "Fri, 01 Jan 2100 00:00:00 +0000",
        "A message dated far ahead.",
    );
    let later = mail(
        "later@mail.example",
        None,
        "Fixture Ada <ada@mail.example>",
        "Tue, 20 Oct 2026 12:00:00 +0000",
        "Arrived after the first pass.",
    );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;
    let first = GmailAdapter::connect(
        MockGmailApi::new(SELF).with_message("t-spoofed", "m1", 1_792_483_200, &spoofed),
        Some(SELF),
    )
    .await
    .expect("connect");
    assert!(sync_adapter(&store, &first, 10).await.expect("first pass").complete);
    store.reopen_sync_cursor(EMAIL_SOURCE, first.partition()).await.expect("reopen");
    let second = GmailAdapter::connect(
        MockGmailApi::new(SELF)
            .with_message("t-spoofed", "m1", 1_792_483_200, &spoofed)
            .with_message("t-later", "m2", 1_792_497_600, &later),
        Some(SELF),
    )
    .await
    .expect("connect");
    assert!(sync_adapter(&store, &second, 10).await.expect("second pass").complete);
    let queries: Vec<Option<String>> = second
        .api()
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            GmailCall::Threads { query, .. } => Some(query),
            _ => None,
        })
        .collect();
    assert_eq!(queries, [Some("after:1792483200".to_string())]);
    let all = transcripts(&store, &every_source()).await;
    assert_eq!(find(&all, "t-later").messages.len(), 1);
}

/// One message that cannot be read (here not a message at all; in the wild
/// one larger than the bounds) is skipped, not fatal: the page and the sync
/// go on and every other message lands, on Gmail, Outlook and IMAP alike.
/// Failing the page would stop the account's sync at that message for good,
/// and anyone can send a mailbox such a message.
#[tokio::test]
async fn an_unreadable_message_is_skipped_not_fatal() {
    use ah_history_adapters::doubles::outlook::MockOutlookApi;
    use ah_history_adapters::email::outlook::OutlookAdapter;
    let good = mail(
        "good@mail.example",
        None,
        "Fixture Ada <ada@mail.example>",
        "Tue, 20 Oct 2026 10:00:00 +0000",
        "The readable heron note.",
    );
    let fixture = StoreFixture::new();
    let store = fixture.open().await;

    let gmail = GmailAdapter::connect(
        MockGmailApi::new(SELF)
            .with_per_page(5)
            .with_message("t-broken", "m-broken", 1_792_483_200, "")
            .with_message("t-good", "m-good", 1_792_490_400, &good),
        Some(SELF),
    )
    .await
    .expect("connect");
    assert!(sync_adapter(&store, &gmail, 10).await.expect("gmail sync").complete);

    let outlook = OutlookAdapter::connect(
        MockOutlookApi::new("00000000-0000-4000-8000-00000000f1c5", SELF)
            .with_per_page(5)
            .with_message("AAMk-broken", "conv-broken", at(1_792_483_200), "")
            .with_message("AAMk-good", "conv-good", at(1_792_490_400), &good),
        Some(SELF),
    )
    .await
    .expect("connect");
    assert!(sync_adapter(&store, &outlook, 10).await.expect("outlook sync").complete);

    let imap = ImapAdapter::new(
        MockImapApi::new().with_message("INBOX", 3, "").with_message("INBOX", 4, &good),
        &imap_server(),
        None,
    )
    .expect("adapter");
    assert!(sync_adapter(&store, &imap, 10).await.expect("imap sync").complete);

    for (partition_name, conversation) in [
        ("gmail:fixture.self@mail.example", "t-good"),
        ("outlook:00000000-0000-4000-8000-00000000f1c5", "conv-good"),
        ("imap:fixture.self@mail.example", "good@mail.example"),
    ] {
        let all = transcripts(&store, &partition(partition_name)).await;
        assert_eq!(all.len(), 1, "{partition_name}: only the readable thread");
        assert!(
            find(&all, conversation).messages[0]
                .message
                .body
                .contains("readable heron note"),
            "{partition_name}"
        );
    }
}
