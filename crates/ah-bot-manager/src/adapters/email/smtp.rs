// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SMTP outbound transport built on `lettre`.
//!
//! Used by [`super::client::RealEmailApiClient::send_message`].
//! Constructs a [`lettre::Message`] with the threading headers
//! (`In-Reply-To`, `References`) the email-thread reconstruction
//! depends on, then dispatches via a `lettre::AsyncSmtpTransport<Tokio1>`
//! pointed at the install's SMTP listener.
//!
//! Mailpit's SMTP listener accepts plain unauthenticated SMTP, so
//! the test fixture wires `with_smtp_plaintext`.  Production
//! deployments use STARTTLS + SMTP-AUTH; we expose
//! [`build_authenticated_transport`] as the production path and
//! [`build_plaintext_transport`] as the test/Mailpit path.

use std::time::Duration;

use lettre::message::{Mailbox, MessageBuilder, header};
use lettre::transport::smtp::AsyncSmtpTransportBuilder;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use super::client::{EmailError, OutboundEmail};

/// SMTP transport handle.  Wraps `lettre`'s `AsyncSmtpTransport` so
/// the call sites can stay decoupled from the lettre type names.
pub struct SmtpTransport {
    inner: AsyncSmtpTransport<Tokio1Executor>,
}

impl SmtpTransport {
    /// Build an authenticated STARTTLS transport — the production
    /// path.  `host:port` is the SMTP listener; `username:password`
    /// authenticates via PLAIN.
    pub fn build_authenticated(
        host: &str,
        port: u16,
        username: &str,
        password: &str,
    ) -> Result<Self, EmailError> {
        let builder: AsyncSmtpTransportBuilder =
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)
                .map_err(|e| EmailError::Smtp(format!("starttls_relay: {e}")))?
                .port(port)
                .credentials(Credentials::new(username.to_string(), password.to_string()))
                .timeout(Some(Duration::from_secs(30)));
        Ok(Self { inner: builder.build() })
    }

    /// Build a plaintext (no-TLS, no-auth) transport — the Mailpit
    /// path.  This matches Mailpit's default listener which accepts
    /// MAIL FROM/RCPT TO/DATA without authentication.
    pub fn build_plaintext(host: &str, port: u16) -> Self {
        let builder: AsyncSmtpTransportBuilder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                .port(port)
                .timeout(Some(Duration::from_secs(30)));
        Self { inner: builder.build() }
    }

    /// Send the given email.  Returns the assigned Message-ID (or
    /// the one the message already carried).
    pub async fn send(&self, outbound: &OutboundEmail) -> Result<String, EmailError> {
        let message = build_message(outbound)?;
        let message_id = message_id_from(&message);
        self.inner.send(message).await.map_err(|e| EmailError::Smtp(e.to_string()))?;
        Ok(message_id)
    }
}

/// Build a [`lettre::Message`] from the [`OutboundEmail`] shape.
/// Populates threading headers when the outbound is a reply.
pub fn build_message(outbound: &OutboundEmail) -> Result<Message, EmailError> {
    let from: Mailbox = outbound
        .from
        .parse()
        .map_err(|e| EmailError::InvalidAddress(format!("from {}: {e}", outbound.from)))?;
    let mut builder: MessageBuilder = Message::builder().from(from).subject(&outbound.subject);

    for to in &outbound.to {
        let mb: Mailbox = to.parse().map_err(|e| EmailError::InvalidAddress(format!("to {to}: {e}")))?;
        builder = builder.to(mb);
    }
    for cc in &outbound.cc {
        let mb: Mailbox = cc.parse().map_err(|e| EmailError::InvalidAddress(format!("cc {cc}: {e}")))?;
        builder = builder.cc(mb);
    }

    // Threading headers — RFC 5322 + RFC 4021 require `<...>` wrapping.
    if let Some(irt) = outbound.in_reply_to.as_ref() {
        builder = builder.in_reply_to(wrap_message_id(irt));
    }
    if !outbound.references.is_empty() {
        let references: String =
            outbound.references.iter().map(|r| wrap_message_id(r)).collect::<Vec<_>>().join(" ");
        builder = builder.references(references);
    }

    let body_text = outbound.text_body.clone();
    let message = match outbound.html_body.as_ref() {
        Some(html) => {
            use lettre::message::{MultiPart, SinglePart};
            builder.multipart(
                MultiPart::alternative()
                    .singlepart(
                        SinglePart::builder()
                            .header(header::ContentType::TEXT_PLAIN)
                            .body(body_text),
                    )
                    .singlepart(
                        SinglePart::builder()
                            .header(header::ContentType::TEXT_HTML)
                            .body(html.clone()),
                    ),
            )
        }
        None => builder.header(header::ContentType::TEXT_PLAIN).body(body_text),
    }
    .map_err(|e| EmailError::Smtp(format!("build message: {e}")))?;

    Ok(message)
}

fn wrap_message_id(id: &str) -> String {
    let trimmed = id.trim();
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        trimmed.to_string()
    } else {
        format!("<{trimmed}>")
    }
}

fn message_id_from(message: &Message) -> String {
    // lettre exposes the assigned Message-ID via the raw formatted
    // body — extract it by scanning the bytes for the header.
    let bytes = message.formatted();
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if line.len() >= 11
            && line.as_bytes()[..11].eq_ignore_ascii_case(b"Message-ID:")
        {
            let value = line[11..].trim();
            return value.trim_start_matches('<').trim_end_matches('>').to_string();
        }
    }
    String::new()
}

/// Build a thread-preserving outbound reply.  Used by the dispatcher
/// to construct the response email from the triggering inbound +
/// the agent's reply text.
///
/// Applies the "Re: " subject prefix iff the original subject doesn't
/// already start with one (case-insensitive) — the M1 spec verifies
/// this with `email_m1_threading_preserves_message_id`.
pub fn build_reply(
    bot_from: &str,
    triggering: &super::mime::ParsedEmail,
    reply_text: &str,
) -> OutboundEmail {
    let subject = ensure_reply_prefix(&triggering.subject);
    let to = vec![triggering.from.clone()];
    let in_reply_to = if triggering.message_id.is_empty() {
        None
    } else {
        Some(triggering.message_id.clone())
    };
    let mut references = triggering.references.clone();
    if !triggering.message_id.is_empty() && !references.contains(&triggering.message_id) {
        references.push(triggering.message_id.clone());
    }
    OutboundEmail {
        from: bot_from.to_string(),
        to,
        cc: Vec::new(),
        subject,
        text_body: reply_text.to_string(),
        html_body: None,
        in_reply_to,
        references,
    }
}

/// Returns the subject with a single `Re: ` prefix.  Idempotent: a
/// subject already prefixed with `Re:` (any case) is returned
/// unchanged.
pub fn ensure_reply_prefix(subject: &str) -> String {
    let trimmed = subject.trim_start();
    if trimmed.len() >= 3 && trimmed[..3].eq_ignore_ascii_case("re:") {
        subject.to_string()
    } else {
        format!("Re: {subject}")
    }
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn ensure_reply_prefix_idempotent() {
        assert_eq!(ensure_reply_prefix("Hello"), "Re: Hello");
        assert_eq!(ensure_reply_prefix("Re: Hello"), "Re: Hello");
        assert_eq!(ensure_reply_prefix("RE: Hello"), "RE: Hello");
        assert_eq!(ensure_reply_prefix("re: Hello"), "re: Hello");
    }
}
