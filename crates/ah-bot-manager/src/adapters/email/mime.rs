// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MIME parsing for inbound emails via `mail-parser`.
//!
//! Surfaces the strongly-typed [`ParsedEmail`] every downstream
//! component (DKIM verify, dispatcher, threading reconstructor) needs:
//! the threading headers (`Message-ID`, `In-Reply-To`, `References`),
//! the addressing (`From`, `To`, `Cc`), the human-readable subject +
//! both bodies (text + html alternative), and the original RFC 5322
//! date.

use mail_parser::{Address, MessageParser};

/// Parsed email shape ready for the dispatcher.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedEmail {
    /// `Message-ID` header (already stripped of `<...>` wrapping).
    /// Empty when the message had no Message-ID — a malformed but
    /// possible state the dispatcher treats as "synthesize one before
    /// replying".
    pub message_id: String,
    /// `In-Reply-To` header — the Message-ID of the email we're
    /// replying to.  Empty when this is a thread root.
    pub in_reply_to: Option<String>,
    /// `References` chain — the topmost entry is the thread root.
    pub references: Vec<String>,
    /// `From:` header — the sender's RFC 5322 address.
    pub from: String,
    /// `To:` header — every direct recipient.
    pub to: Vec<String>,
    /// `Cc:` header — every CC recipient.
    pub cc: Vec<String>,
    /// `Subject:` header.  Empty when the message had no Subject.
    pub subject: String,
    /// `text/plain` body (decoded).  Empty when the message had only
    /// an HTML body.
    pub text_body: String,
    /// `text/html` body (decoded).
    pub html_body: Option<String>,
    /// `Date:` header verbatim.  Empty when absent.
    pub date: String,
}

impl ParsedEmail {
    /// Parse raw RFC 5322 bytes into a [`ParsedEmail`].  Returns
    /// `None` when `mail-parser` rejects the blob as unparseable.
    pub fn parse(raw: &[u8]) -> Option<Self> {
        let message = MessageParser::default().parse(raw)?;

        let message_id =
            message.message_id().map(|s| strip_brackets(s).to_string()).unwrap_or_default();

        let in_reply_to = match message.in_reply_to().as_text_list() {
            Some(list) if !list.is_empty() => Some(strip_brackets(list[0].as_ref()).to_string()),
            _ => message.in_reply_to().as_text().map(|s| strip_brackets(s).to_string()),
        }
        .filter(|s| !s.is_empty());

        let references: Vec<String> = match message.references().as_text_list() {
            Some(list) => list.iter().map(|s| strip_brackets(s.as_ref()).to_string()).collect(),
            None => Vec::new(),
        };

        let from = address_to_list(message.from()).into_iter().next().unwrap_or_default();
        let to = address_to_list(message.to());
        let cc = address_to_list(message.cc());

        let subject = message.subject().map(|s| s.to_string()).unwrap_or_default();

        let text_body = message.body_text(0).map(|s| s.to_string()).unwrap_or_default();
        let html_body = message.body_html(0).map(|s| s.to_string());

        let date = message.date().map(|d| d.to_rfc822()).unwrap_or_default();

        Some(Self {
            message_id,
            in_reply_to,
            references,
            from,
            to,
            cc,
            subject,
            text_body,
            html_body,
            date,
        })
    }

    /// True when the address `addr` appears in the message's recipient
    /// (`To:` or `Cc:`) list.  Used by the `Addressed` mention
    /// classifier — the bot is "mentioned" iff its mailbox address
    /// appears in the recipient envelope.
    pub fn addresses_recipient(&self, addr: &str) -> bool {
        let needle = addr.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return false;
        }
        self.to
            .iter()
            .chain(self.cc.iter())
            .any(|a| a.trim().to_ascii_lowercase() == needle)
    }
}

/// Strip leading `<` and trailing `>` from a Message-ID style token.
fn strip_brackets(s: &str) -> &str {
    let s = s.trim();
    let s = s.strip_prefix('<').unwrap_or(s);
    let s = s.strip_suffix('>').unwrap_or(s);
    s
}

fn address_to_list(addr: Option<&Address<'_>>) -> Vec<String> {
    let mut out = Vec::new();
    match addr {
        Some(Address::List(list)) => {
            for entry in list {
                if let Some(a) = entry.address.as_deref() {
                    out.push(a.to_string());
                }
            }
        }
        Some(Address::Group(groups)) => {
            for group in groups {
                for entry in &group.addresses {
                    if let Some(a) = entry.address.as_deref() {
                        out.push(a.to_string());
                    }
                }
            }
        }
        None => {}
    }
    out
}

#[cfg(test)]
mod local_tests {
    use super::*;

    #[test]
    fn parse_minimal_email_extracts_headers() {
        let raw = b"From: alice@example.com\r\n\
                    To: bot@acme.com\r\n\
                    Subject: Hello\r\n\
                    Message-ID: <abc-123@example.com>\r\n\
                    Date: Fri, 11 Jul 2003 21:00:37 -0700\r\n\
                    \r\n\
                    hello there\r\n";
        let parsed = ParsedEmail::parse(raw).expect("parse");
        assert_eq!(parsed.message_id, "abc-123@example.com");
        assert_eq!(parsed.from, "alice@example.com");
        assert_eq!(parsed.to, vec!["bot@acme.com"]);
        assert_eq!(parsed.subject, "Hello");
        assert_eq!(parsed.text_body.trim(), "hello there");
        assert!(parsed.in_reply_to.is_none());
        assert!(parsed.references.is_empty());
    }

    #[test]
    fn parse_threading_headers() {
        let raw = b"From: alice@example.com\r\n\
                    To: bot@acme.com\r\n\
                    Subject: Re: Hello\r\n\
                    Message-ID: <reply-1@example.com>\r\n\
                    In-Reply-To: <root-1@example.com>\r\n\
                    References: <root-1@example.com> <reply-0@example.com>\r\n\
                    \r\n\
                    reply body\r\n";
        let parsed = ParsedEmail::parse(raw).expect("parse");
        assert_eq!(parsed.message_id, "reply-1@example.com");
        assert_eq!(parsed.in_reply_to.as_deref(), Some("root-1@example.com"));
        assert_eq!(
            parsed.references,
            vec![
                "root-1@example.com".to_string(),
                "reply-0@example.com".to_string()
            ]
        );
    }

    #[test]
    fn addresses_recipient_matches_to_and_cc() {
        let raw = b"From: alice@example.com\r\n\
                    To: bot@acme.com, somebody@else.com\r\n\
                    Cc: cc@acme.com\r\n\
                    Subject: x\r\n\
                    Message-ID: <m@x>\r\n\
                    \r\n\
                    body\r\n";
        let parsed = ParsedEmail::parse(raw).expect("parse");
        assert!(parsed.addresses_recipient("bot@acme.com"));
        assert!(parsed.addresses_recipient("BOT@ACME.COM"));
        assert!(parsed.addresses_recipient("cc@acme.com"));
        assert!(!parsed.addresses_recipient("other@acme.com"));
    }
}
