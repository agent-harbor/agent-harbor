// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E-mail into the `email` source: one conversation per thread.
//!
//! Every e-mail adapter reads raw RFC 5322 messages (Gmail's `format=raw`,
//! IMAP's `BODY.PEEK[]`) and hands them to [`parse_mail`]:
//!
//! - **threading** follows RFC 5322 § 3.6.4: a message's thread is the first
//!   id of its `References`, else its `In-Reply-To`, else its own
//!   `Message-ID` (Gmail supplies its own thread id instead); a message
//!   replies to its `In-Reply-To`;
//! - **the body** is the `text/plain` part when there is one, else the HTML
//!   part converted to Markdown ([`crate::markdown::html_to_markdown`]);
//! - **names** come from the `From` header's display name, else its address;
//! - **attachments** keep their name and type, and the text of text
//!   attachments ([`crate::attachments`]);
//! - **roles**: the account's own address is `self`; an `Auto-Submitted`
//!   message other than `no` (RFC 3834) is a `bot`;
//! - **an unreadable message** (too large, not a message) is skipped with a
//!   warning rather than failing its page ([`readable`]), so one message
//!   anyone can send cannot stop the account's sync.
//!
//! [`threads_of`] groups parsed messages into conversations; the store merges
//! a thread written again, so a reply fetched in a later page joins its
//! thread.

pub mod gmail;
pub mod imap;
pub mod outlook;

use std::collections::BTreeMap;

use ah_domain_types::conversation::{
    ConversationTranscript, ConversationUnit, EMAIL_SOURCE, HistoryAttachment, HistoryAuthorRole,
};
use ah_local_db::history::SyncAccount;
use chrono::{DateTime, Utc};
use mail_parser::{MessageParser, MimeHeaders as _};

use crate::attachments::{attachment, extract_text};
use crate::error::AdapterError;
use crate::markdown::html_to_markdown;
use crate::model::{ConversationHead, DraftMessage, assemble, bounded, instant_of};

/// The most characters of one message body kept.
pub const MAX_BODY_CHARS: usize = 256 * 1024;
/// The largest raw message read (25 MiB, the common provider limit).
pub const MAX_MESSAGE_BYTES: usize = 25 * 1024 * 1024;

/// One parsed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMail {
    /// Its `Message-ID` (without angle brackets), or a fallback.
    pub message_id: String,
    /// Its thread's root id.
    pub thread: String,
    /// The message it replies to.
    pub in_reply_to: Option<String>,
    /// The subject.
    pub subject: String,
    /// The sender's address.
    pub from_address: Option<String>,
    /// The sender's name.
    pub from_name: Option<String>,
    /// The recipients (`To`, `Cc`), names or addresses.
    pub recipients: Vec<String>,
    /// When it was sent.
    pub at: DateTime<Utc>,
    /// The body, as Markdown.
    pub body: String,
    /// Its attachments.
    pub attachments: Vec<HistoryAttachment>,
    /// Whether it was sent automatically.
    pub automatic: bool,
}

fn bare_id(raw: &str) -> String {
    raw.trim().trim_start_matches('<').trim_end_matches('>').trim().to_string()
}

fn ids_of(value: &mail_parser::HeaderValue<'_>) -> Vec<String> {
    match value.as_text_list() {
        Some(list) => list
            .iter()
            .flat_map(|item| item.split_whitespace().map(bare_id).collect::<Vec<_>>())
            .filter(|id| !id.is_empty())
            .collect(),
        None => Vec::new(),
    }
}

/// Parse a raw message. `fallback_id` names a message without a
/// `Message-ID` (the provider's own id), `received` dates one without a
/// `Date`.
///
/// # Errors
///
/// [`AdapterError::Malformed`] when the bytes are not a message, or larger
/// than [`MAX_MESSAGE_BYTES`].
pub fn parse_mail(
    platform: &'static str,
    raw: &[u8],
    fallback_id: &str,
    received: Option<DateTime<Utc>>,
) -> Result<ParsedMail, AdapterError> {
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(AdapterError::malformed(
            platform,
            format!("message {fallback_id} is larger than {MAX_MESSAGE_BYTES} bytes"),
        ));
    }
    let message = MessageParser::default().parse(raw).ok_or_else(|| {
        AdapterError::malformed(platform, format!("message {fallback_id} is not RFC 5322"))
    })?;
    if message.headers().is_empty() {
        return Err(AdapterError::malformed(
            platform,
            format!("message {fallback_id} has no headers"),
        ));
    }
    let message_id = message
        .message_id()
        .map(bare_id)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| fallback_id.to_string());
    let in_reply_to = ids_of(message.in_reply_to()).into_iter().next();
    let references = ids_of(message.references());
    let thread = references
        .first()
        .cloned()
        .or_else(|| in_reply_to.clone())
        .unwrap_or_else(|| message_id.clone());
    let from = message.from().and_then(|from| from.first());
    let from_address = from.and_then(|f| f.address()).map(|a| a.trim().to_ascii_lowercase());
    let from_name = from
        .and_then(|f| f.name())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    let mut recipients = Vec::new();
    for list in [message.to(), message.cc()].into_iter().flatten() {
        for addr in list.iter() {
            let name = addr
                .name()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .or_else(|| addr.address().map(|a| a.trim().to_ascii_lowercase()));
            if let Some(name) = name {
                if !recipients.contains(&name) {
                    recipients.push(name);
                }
            }
        }
    }
    let at = message
        .date()
        .and_then(|date| instant_of(date.to_timestamp(), 0))
        .or(received)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH);
    let html_only = message.text_part(0).is_some_and(|part| part.is_text_html());
    let body = if html_only {
        message.body_html(0).map(|html| html_to_markdown(&html)).unwrap_or_default()
    } else {
        message.body_text(0).map(|text| text.replace("\r\n", "\n")).unwrap_or_default()
    };
    let attachments = message
        .attachments()
        .map(|part| {
            let name = part.attachment_name().unwrap_or("attachment").to_string();
            let media = part.content_type().map(|ct| match ct.subtype() {
                Some(sub) => format!("{}/{}", ct.ctype(), sub),
                None => ct.ctype().to_string(),
            });
            let text = extract_text(&name, media.as_deref(), part.contents());
            attachment(&name, media.as_deref(), None, text)
        })
        .collect();
    let automatic = message
        .header_raw("Auto-Submitted")
        .is_some_and(|value| !value.trim().eq_ignore_ascii_case("no"));
    Ok(ParsedMail {
        message_id,
        thread,
        in_reply_to,
        subject: message.subject().unwrap_or_default().trim().to_string(),
        from_address,
        from_name,
        recipients,
        at,
        body: bounded(body.trim(), MAX_BODY_CHARS),
        attachments,
        automatic,
    })
}

/// One message read and parsed, or `None` when the message itself cannot be
/// read (larger than [`MAX_MESSAGE_BYTES`] or the response bound, not a
/// message): such a message is skipped, with a warning naming its provider
/// id, because no retry makes it readable, and failing the page would stop
/// the account's sync at it for good (anyone can send a mailbox an oversized
/// or broken message). Every other failure (authentication, throttling, the
/// transport) is returned and ends the page.
///
/// # Errors
///
/// The failures that are not the message's own.
pub(crate) fn readable(
    platform: &'static str,
    provider_id: &str,
    parsed: Result<ParsedMail, AdapterError>,
) -> Result<Option<ParsedMail>, AdapterError> {
    match parsed {
        Ok(mail) => Ok(Some(mail)),
        Err(error @ AdapterError::Malformed { .. }) => {
            tracing::warn!(
                platform,
                message = provider_id,
                %error,
                "history adapter skipped a message it cannot read"
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A subject without its reply and forward prefixes, for a thread's title.
pub fn thread_title(subject: &str) -> String {
    let mut title = subject.trim();
    loop {
        let lower = title.to_ascii_lowercase();
        let stripped = ["re:", "fwd:", "fw:", "aw:", "sv:", "tr:"]
            .iter()
            .find_map(|prefix| lower.starts_with(prefix).then(|| title[prefix.len()..].trim()));
        match stripped {
            Some(rest) => title = rest,
            None => break,
        }
    }
    if title.is_empty() {
        "(no subject)".to_string()
    } else {
        title.to_string()
    }
}

/// Group parsed messages into thread conversations of `account`'s mailbox,
/// keyed by `thread_key` (the message's own thread, or the provider's).
/// `self_address` is the account's address; `url` names a thread on the
/// provider.
pub fn threads_of(
    account: &SyncAccount,
    self_address: Option<&str>,
    mails: Vec<(String, ParsedMail)>,
    url: &dyn Fn(&str) -> Option<String>,
) -> Vec<ConversationTranscript> {
    let mut threads: BTreeMap<String, Vec<ParsedMail>> = BTreeMap::new();
    for (key, mail) in mails {
        threads.entry(key).or_default().push(mail);
    }
    let me = self_address.map(str::to_ascii_lowercase);
    threads
        .into_iter()
        .map(|(key, mails)| {
            let mut sorted = mails;
            sorted.sort_by_key(|m| m.at);
            let title = sorted.first().map(|m| thread_title(&m.subject)).unwrap_or_default();
            let mut participants: Vec<String> = Vec::new();
            for mail in &sorted {
                for name in &mail.recipients {
                    if !participants.contains(name) {
                        participants.push(name.clone());
                    }
                }
            }
            let drafts = sorted
                .into_iter()
                .map(|mail| {
                    let role = if mail.from_address.is_some() && mail.from_address == me {
                        HistoryAuthorRole::SelfUser
                    } else if mail.automatic {
                        HistoryAuthorRole::Bot
                    } else {
                        HistoryAuthorRole::OtherHuman
                    };
                    DraftMessage {
                        id: mail.message_id.clone(),
                        author_id: mail
                            .from_address
                            .clone()
                            .unwrap_or_else(|| "unknown".to_string()),
                        author_name: mail.from_name.clone().or(mail.from_address.clone()),
                        role,
                        body: if mail.subject.is_empty() {
                            mail.body
                        } else {
                            format!("**{}**\n\n{}", mail.subject, mail.body)
                        },
                        at: mail.at,
                        reply_to: mail.in_reply_to,
                        thread: Some(key.clone()),
                        edited_at: None,
                        reactions: Vec::new(),
                        attachments: mail.attachments,
                    }
                })
                .collect();
            assemble(
                EMAIL_SOURCE,
                account,
                ConversationHead {
                    platform_id: key.clone(),
                    title,
                    unit: ConversationUnit::BoundedThread,
                    url: url(&key),
                    participants,
                },
                &key,
                drafts,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIL: &str = "Message-ID: <reply-2@mail.example>\r\n\
        In-Reply-To: <root-1@mail.example>\r\n\
        References: <root-1@mail.example> <reply-1@mail.example>\r\n\
        From: Fixture Bea <bea@mail.example>\r\n\
        To: Fixture Ada <ada@mail.example>, team@mail.example\r\n\
        Subject: Re: Re: Quarterly plan\r\n\
        Date: Tue, 20 Oct 2026 08:00:00 +0000\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n\
        --b1\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
        <p>See the <b>attached</b> notes.</p>\r\n\
        --b1\r\nContent-Type: text/plain; name=\"notes.txt\"\r\n\
        Content-Disposition: attachment; filename=\"notes.txt\"\r\n\r\n\
        the heron budget is approved\r\n\
        --b1\r\nContent-Type: image/png; name=\"chart.png\"\r\n\
        Content-Disposition: attachment; filename=\"chart.png\"\r\n\
        Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--b1--\r\n";

    /// A reply is threaded under its first reference, replies to its
    /// In-Reply-To, has its HTML body as Markdown, its sender's name, its
    /// recipients, and the text of its text attachment only.
    #[test]
    fn a_mime_message_is_parsed_into_the_model() {
        let mail = parse_mail("imap", MAIL.as_bytes(), "uid-7", None).expect("parse");
        assert_eq!(mail.message_id, "reply-2@mail.example");
        assert_eq!(mail.thread, "root-1@mail.example");
        assert_eq!(mail.in_reply_to.as_deref(), Some("root-1@mail.example"));
        assert_eq!(mail.from_name.as_deref(), Some("Fixture Bea"));
        assert_eq!(mail.from_address.as_deref(), Some("bea@mail.example"));
        assert_eq!(mail.recipients, ["Fixture Ada", "team@mail.example"]);
        assert_eq!(mail.body, "See the **attached** notes.");
        assert_eq!(mail.at.timestamp(), 1_792_483_200);
        assert_eq!(mail.attachments.len(), 2);
        assert_eq!(mail.attachments[0].name, "notes.txt");
        assert_eq!(
            mail.attachments[0].extracted_text.as_deref(),
            Some("the heron budget is approved")
        );
        assert_eq!(mail.attachments[1].extracted_text, None);
        assert_eq!(thread_title(&mail.subject), "Quarterly plan");
        assert!(matches!(
            parse_mail("imap", b"", "uid-8", None),
            Err(AdapterError::Malformed { .. })
        ));
    }
}
