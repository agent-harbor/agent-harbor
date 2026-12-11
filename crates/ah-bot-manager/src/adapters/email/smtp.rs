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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use super::client::{EmailError, OutboundEmail};
use super::text::strip_prefix_ignore_ascii_case;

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
        Ok(Self {
            inner: builder.build(),
        })
    }

    /// Build a plaintext (no-TLS, no-auth) transport — the Mailpit
    /// path.  This matches Mailpit's default listener which accepts
    /// MAIL FROM/RCPT TO/DATA without authentication.
    pub fn build_plaintext(host: &str, port: u16) -> Self {
        let builder: AsyncSmtpTransportBuilder =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                .port(port)
                .timeout(Some(Duration::from_secs(30)));
        Self {
            inner: builder.build(),
        }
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
    // The Message-ID is assigned here, not left to the transport, so the send
    // can report it: an agent's message is recorded under it (EML-AREQ1), and
    // a reply from the counterparty names it in `In-Reply-To`.
    // https://www.rfc-editor.org/rfc/rfc5322#section-3.6.4
    let message_id = format!(
        "<{}@{}>",
        uuid::Uuid::new_v4().simple(),
        from.email.domain()
    );
    let mut builder: MessageBuilder = Message::builder()
        .from(from)
        .subject(&outbound.subject)
        .message_id(Some(message_id));

    for to in &outbound.to {
        let mb: Mailbox =
            to.parse().map_err(|e| EmailError::InvalidAddress(format!("to {to}: {e}")))?;
        builder = builder.to(mb);
    }
    for cc in &outbound.cc {
        let mb: Mailbox =
            cc.parse().map_err(|e| EmailError::InvalidAddress(format!("cc {cc}: {e}")))?;
        builder = builder.cc(mb);
    }

    // Threading headers — RFC 5322 + RFC 4021 require `<...>` wrapping.
    if let Some(irt) = outbound.in_reply_to.as_ref() {
        builder = builder.in_reply_to(wrap_message_id(irt));
    }
    if !outbound.references.is_empty() {
        let references: String = outbound
            .references
            .iter()
            .map(|r| wrap_message_id(r))
            .collect::<Vec<_>>()
            .join(" ");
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
        if line.len() >= 11 && line.as_bytes()[..11].eq_ignore_ascii_case(b"Message-ID:") {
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

/// Email-Channel M2: validate SMTP credentials by opening a connection,
/// running EHLO + (optional) AUTH PLAIN + NOOP + QUIT.  Returns
/// `Ok(())` on success; the error carries an admin-readable diagnostic.
///
/// We hand-roll the SMTP conversation (rather than using lettre's
/// transport) because lettre defers connection failures until the
/// first `send()`; the install path needs to discover bad credentials
/// at *validation* time so the operator sees a useful 400.  The
/// hand-rolled path is ~80 lines and only exercises the documented
/// SMTP commands.
///
/// `plaintext = true` skips the AUTH step (the Mailpit-style path).
/// Production callers pass `false` and the function runs `AUTH PLAIN`
/// against the supplied credentials.
pub async fn validate_smtp_credentials(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    plaintext: bool,
) -> Result<(), EmailError> {
    let connect_addr = format!("{host}:{port}");
    let tcp = tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(&connect_addr))
        .await
        .map_err(|_| EmailError::Smtp(format!("connect to {connect_addr}: timeout")))?
        .map_err(|e| EmailError::Smtp(format!("connect to {connect_addr}: {e}")))?;
    let (read_half, mut write_half) = tcp.into_split();
    let mut reader = BufReader::new(read_half);

    // Greeting (220 ...).
    let greeting = read_smtp_response(&mut reader).await?;
    if !greeting.starts_with("220") {
        return Err(EmailError::Smtp(format!(
            "SMTP greeting was not 220: {greeting}"
        )));
    }

    // EHLO ah-validator.
    write_half
        .write_all(b"EHLO ah-validator\r\n")
        .await
        .map_err(|e| EmailError::Smtp(format!("write EHLO: {e}")))?;
    let ehlo = read_smtp_response(&mut reader).await?;
    if !ehlo.starts_with("250") {
        return Err(EmailError::Smtp(format!("EHLO rejected: {ehlo}")));
    }

    if !plaintext {
        // AUTH PLAIN: payload is base64("\0username\0password").
        let mut auth_payload = Vec::new();
        auth_payload.push(0u8);
        auth_payload.extend_from_slice(username.as_bytes());
        auth_payload.push(0u8);
        auth_payload.extend_from_slice(password.as_bytes());
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&auth_payload);
        let cmd = format!("AUTH PLAIN {b64}\r\n");
        write_half
            .write_all(cmd.as_bytes())
            .await
            .map_err(|e| EmailError::Smtp(format!("write AUTH: {e}")))?;
        let auth_resp = read_smtp_response(&mut reader).await?;
        if !auth_resp.starts_with("235") {
            return Err(EmailError::Smtp(format!("AUTH PLAIN failed: {auth_resp}")));
        }
    }

    // NOOP.
    write_half
        .write_all(b"NOOP\r\n")
        .await
        .map_err(|e| EmailError::Smtp(format!("write NOOP: {e}")))?;
    let noop = read_smtp_response(&mut reader).await?;
    if !noop.starts_with("250") && !noop.starts_with("200") {
        return Err(EmailError::Smtp(format!("NOOP failed: {noop}")));
    }

    // QUIT.
    let _ = write_half.write_all(b"QUIT\r\n").await;
    let _ = read_smtp_response(&mut reader).await;

    Ok(())
}

/// Read one SMTP response (one logical reply; multi-line replies use
/// `<code>-<text>` continuation lines and end with `<code> <text>`).
async fn read_smtp_response<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<String, EmailError> {
    let mut accumulated = String::new();
    loop {
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
            .await
            .map_err(|_| EmailError::Smtp("SMTP read: timeout".to_string()))?
            .map_err(|e| EmailError::Smtp(format!("SMTP read: {e}")))?;
        if read == 0 {
            return Err(EmailError::Smtp("SMTP connection closed".to_string()));
        }
        // Multi-line continuation: lines start with "<code>-".
        let bytes = line.as_bytes();
        let is_continuation = bytes.len() >= 4 && bytes[3] == b'-';
        if accumulated.is_empty() {
            accumulated.push_str(line.trim_end_matches(['\r', '\n']));
        } else {
            accumulated.push(' ');
            accumulated.push_str(line.trim_end_matches(['\r', '\n']));
        }
        if !is_continuation {
            return Ok(accumulated);
        }
    }
}

/// Returns the subject with a single `Re: ` prefix.  Idempotent: a
/// subject already prefixed with `Re:` (any case) is returned
/// unchanged.
///
/// `subject` is the triggering inbound's Subject, untrusted UTF-8: the
/// comparison must not cut it inside a multi-byte character, as
/// `trimmed[..3]` did for `Привет` (audit-mgr #641).
pub fn ensure_reply_prefix(subject: &str) -> String {
    if strip_prefix_ignore_ascii_case(subject.trim_start(), "re:").is_some() {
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

    // ---- audit-mgr #641: untrusted UTF-8 never panics the reply builder ----

    use crate::adapters::email::text::test_support::{
        AUDIT_641_TEXTS, mail_text, multibyte_char_across_byte, no_panic_config,
    };
    use proptest::prelude::*;

    #[test]
    fn ensure_reply_prefix_prefixes_non_latin_subjects_without_panicking() {
        let mut subjects: Vec<String> = AUDIT_641_TEXTS.iter().map(|s| s.to_string()).collect();
        subjects.extend(multibyte_char_across_byte(3));
        for subject in subjects {
            assert_eq!(
                ensure_reply_prefix(&subject),
                format!("Re: {subject}"),
                "{subject:?}"
            );
            let indented = format!("  {subject}");
            assert_eq!(
                ensure_reply_prefix(&indented),
                format!("Re: {indented}"),
                "{subject:?}"
            );
            let replied = format!("RE: {subject}");
            assert_eq!(ensure_reply_prefix(&replied), replied, "{subject:?}");
        }
    }

    #[test]
    fn build_reply_to_a_non_latin_subject_prefixes_it() {
        let triggering = crate::adapters::email::mime::ParsedEmail {
            message_id: "m1@example.test".to_string(),
            from: "alice@example.test".to_string(),
            subject: "Привет".to_string(),
            ..Default::default()
        };
        let reply = build_reply("bot@example.test", &triggering, "hi");
        assert_eq!(reply.subject, "Re: Привет");
        assert_eq!(reply.in_reply_to.as_deref(), Some("m1@example.test"));
    }

    /// Reply prefixes in several cases, for the generated subjects.
    const REPLY_WORDS: &[&str] = &["Re:", "re:", "RE: ", "Fwd:", " "];

    proptest! {
        #![proptest_config(no_panic_config())]

        /// No Subject panics the reply builder, and the reply's Subject is
        /// either the original (already a reply) or the original after a
        /// single `Re: `.
        #[test]
        fn ensure_reply_prefix_never_panics(subject in mail_text(REPLY_WORDS)) {
            let reply = ensure_reply_prefix(&subject);
            let prefixed = format!("Re: {subject}");
            prop_assert!(reply == subject || reply == prefixed);
            prop_assert!(reply.trim_start().to_ascii_lowercase().starts_with("re:"));
        }
    }
}
