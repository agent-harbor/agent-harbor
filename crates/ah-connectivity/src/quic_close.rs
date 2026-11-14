// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured, log-safe descriptions of why a QUIC connection or stream ended.
//!
//! When a peer closes a QUIC connection it says why: an application close
//! carries an application-defined error code and a reason phrase, a transport
//! close carries a transport error code and a reason phrase
//! ([RFC 9000 §19.19](https://www.rfc-editor.org/rfc/rfc9000.html#section-19.19)),
//! and a stream can be reset or stopped with its own application code
//! ([RFC 9000 §19.4–19.5](https://www.rfc-editor.org/rfc/rfc9000.html#section-19.4)).
//! `quinn` exposes all of that through [`quinn::ConnectionError`],
//! [`quinn::ReadError`] and [`quinn::WriteError`], but the moment such an error
//! is flattened into a string, or wrapped in `anyhow` context and logged with
//! plain `{}`, the code and the reason are gone, and an operator can no longer
//! tell a peer that refused the identity from one that was overloaded,
//! restarted, or rejected the protocol version.
//!
//! [`QuicCloseDescription`] keeps those facts as fields (for structured
//! `tracing` keys) and renders them concisely. The reason phrase is **remote
//! input**, so it is never passed through verbatim: it is decoded as lossy
//! UTF-8, every control, line-separator and bidi character is escaped, and it
//! is truncated to
//! [`MAX_REASON_BYTES`].
//!
//! [`describe_error_chain`] is the entry point for code that holds an
//! `anyhow::Error`: it keeps the caller's context messages and replaces the
//! quinn error (and everything below it) with the sanitized description.

use std::fmt;

/// The longest close reason, in bytes of sanitized text, a description keeps.
/// QUIC lets a reason phrase fill a whole packet; a log line or a status field
/// does not need more than this to identify the cause.
pub const MAX_REASON_BYTES: usize = 256;

/// Why a QUIC connection or stream ended, as far as this endpoint knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicCloseDescription {
    /// A stable snake_case name for the cause, suitable as a structured log
    /// value: `application_closed`, `connection_closed` (the peer's transport
    /// layer closed it), `transport_error` (this endpoint detected a protocol
    /// violation), `reset`, `timed_out`, `locally_closed`, `version_mismatch`,
    /// `cids_exhausted`, `stream_reset`, `stream_stopped`, `stream_closed`,
    /// `illegal_ordered_read` or `zero_rtt_rejected`.
    pub kind: &'static str,
    /// The application or transport error code, when the cause carries one.
    pub code: Option<u64>,
    /// The QUIC name of a transport error code (`PROTOCOL_VIOLATION`, …), or,
    /// for an application close, the name of an Agent Harbor close code this
    /// build knows ([`application_close_code_name`]: a gateway's `Hello`
    /// refusal such as `hello_refused_tenant_mismatch`). `None` for an
    /// application code this build cannot name.
    pub code_name: Option<String>,
    /// The peer's (or the local transport's) reason phrase, sanitized with
    /// [`sanitize_reason`]. `None` when the cause carries no reason or it was
    /// empty.
    pub reason: Option<String>,
}

impl QuicCloseDescription {
    fn bare(kind: &'static str) -> Self {
        Self {
            kind,
            code: None,
            code_name: None,
            reason: None,
        }
    }

    fn with_code(kind: &'static str, code: u64) -> Self {
        Self {
            code: Some(code),
            ..Self::bare(kind)
        }
    }

    fn with_reason(mut self, reason: &[u8]) -> Self {
        let sanitized = sanitize_reason(reason);
        self.reason = (!sanitized.is_empty()).then_some(sanitized);
        self
    }
}

impl fmt::Display for QuicCloseDescription {
    /// `quic application_closed code=0x2a reason="hub is overloaded"`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "quic {}", self.kind)?;
        if let Some(code) = self.code {
            write!(f, " code={code:#x}")?;
            if let Some(name) = &self.code_name {
                write!(f, " ({name})")?;
            }
        }
        if let Some(reason) = &self.reason {
            // `sanitize_reason` escaped every quote and backslash, so the
            // reason cannot break out of these delimiters.
            write!(f, " reason=\"{reason}\"")?;
        }
        Ok(())
    }
}

/// Make a remote-supplied reason phrase safe to log and display: decode it as
/// lossy UTF-8, escape control characters, the Unicode line and paragraph
/// separators, the bidirectional-text controls that can make a log line read
/// differently from what it contains, backslashes
/// and double quotes (Rust's [`char::escape_default`] spelling), and cut it at
/// [`MAX_REASON_BYTES`] on a character boundary, marking the cut with `…`.
pub fn sanitize_reason(raw: &[u8]) -> String {
    /// Unicode bidirectional formatting characters (UAX #9, "Explicit
    /// Directional Formatting Characters"); `char::is_control` does not cover
    /// them because they are format (`Cf`), not control (`Cc`), characters.
    /// <https://www.unicode.org/reports/tr9/#Explicit_Directional_Embeddings>
    fn is_bidi_control(ch: char) -> bool {
        matches!(
            ch,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
    }
    /// LINE SEPARATOR and PARAGRAPH SEPARATOR (`Zl`, `Zp`): not `Cc` either,
    /// but many log viewers and terminals start a new line at them, which
    /// would let a reason forge a log line just as `\n` would.
    fn is_line_break(ch: char) -> bool {
        matches!(ch, '\u{2028}' | '\u{2029}')
    }

    let decoded = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(decoded.len().min(MAX_REASON_BYTES + 4));
    for ch in decoded.chars() {
        let escaped: String = if ch.is_control()
            || is_bidi_control(ch)
            || is_line_break(ch)
            || ch == '"'
            || ch == '\\'
        {
            ch.escape_default().collect()
        } else {
            ch.to_string()
        };
        if out.len() + escaped.len() > MAX_REASON_BYTES {
            out.push('…');
            break;
        }
        out.push_str(&escaped);
    }
    out
}

/// The name of a QUIC application close code an Agent Harbor peer closes the
/// executor connection with: one of the gateway's `Hello` refusals
/// ([`HelloRefusal`], `specs/Executor-Enrollment.md` §4.2.1), which include the
/// code a live connection whose SVID stopped being active is closed with.
/// `None` for any other code.
///
/// Only connection-level application closes are named. Stream reset and stop
/// codes are a separate space (RFC 9000 §20.2 leaves both to the application),
/// and this protocol defines none.
///
/// [`HelloRefusal`]: crate::control_messages::HelloRefusal
pub fn application_close_code_name(code: u64) -> Option<&'static str> {
    crate::control_messages::HelloRefusal::from_close_code(code).map(|refusal| refusal.name())
}

/// Describe why a QUIC connection was lost.
pub fn describe_connection_error(error: &quinn::ConnectionError) -> QuicCloseDescription {
    use quinn::ConnectionError as E;
    match error {
        E::ApplicationClosed(close) => {
            let code = close.error_code.into_inner();
            QuicCloseDescription {
                code_name: application_close_code_name(code).map(str::to_string),
                ..QuicCloseDescription::with_code("application_closed", code)
            }
            .with_reason(&close.reason)
        }
        E::ConnectionClosed(close) => QuicCloseDescription {
            code_name: Some(format!("{:?}", close.error_code)),
            ..QuicCloseDescription::with_code("connection_closed", u64::from(close.error_code))
        }
        .with_reason(&close.reason),
        E::TransportError(transport) => QuicCloseDescription {
            code_name: Some(format!("{:?}", transport.code)),
            ..QuicCloseDescription::with_code("transport_error", u64::from(transport.code))
        }
        .with_reason(transport.reason.as_bytes()),
        E::VersionMismatch => QuicCloseDescription::bare("version_mismatch"),
        E::Reset => QuicCloseDescription::bare("reset"),
        E::TimedOut => QuicCloseDescription::bare("timed_out"),
        E::LocallyClosed => QuicCloseDescription::bare("locally_closed"),
        E::CidsExhausted => QuicCloseDescription::bare("cids_exhausted"),
    }
}

/// Describe why reading a QUIC stream failed. A lost connection is described
/// by its connection-level cause, which is the interesting one.
pub fn describe_read_error(error: &quinn::ReadError) -> QuicCloseDescription {
    use quinn::ReadError as E;
    match error {
        E::ConnectionLost(lost) => describe_connection_error(lost),
        E::Reset(code) => QuicCloseDescription::with_code("stream_reset", code.into_inner()),
        E::ClosedStream => QuicCloseDescription::bare("stream_closed"),
        E::IllegalOrderedRead => QuicCloseDescription::bare("illegal_ordered_read"),
        E::ZeroRttRejected => QuicCloseDescription::bare("zero_rtt_rejected"),
    }
}

/// Describe why writing a QUIC stream failed. A lost connection is described
/// by its connection-level cause, which is the interesting one.
pub fn describe_write_error(error: &quinn::WriteError) -> QuicCloseDescription {
    use quinn::WriteError as E;
    match error {
        E::ConnectionLost(lost) => describe_connection_error(lost),
        E::Stopped(code) => QuicCloseDescription::with_code("stream_stopped", code.into_inner()),
        E::ClosedStream => QuicCloseDescription::bare("stream_closed"),
        E::ZeroRttRejected => QuicCloseDescription::bare("zero_rtt_rejected"),
    }
}

/// Describe `error` itself if it is one of quinn's connection or stream
/// errors; `None` otherwise. Does not look at its sources.
fn describe_one(error: &(dyn std::error::Error + 'static)) -> Option<QuicCloseDescription> {
    if let Some(e) = error.downcast_ref::<quinn::ConnectionError>() {
        return Some(describe_connection_error(e));
    }
    if let Some(e) = error.downcast_ref::<quinn::ReadError>() {
        return Some(describe_read_error(e));
    }
    if let Some(e) = error.downcast_ref::<quinn::WriteError>() {
        return Some(describe_write_error(e));
    }
    if error.downcast_ref::<quinn::ClosedStream>().is_some() {
        return Some(QuicCloseDescription::bare("stream_closed"));
    }
    None
}

/// The outermost quinn connection or stream error in `error`'s chain, described.
pub fn find_quic_close(error: &anyhow::Error) -> Option<QuicCloseDescription> {
    error.chain().find_map(describe_one)
}

/// Render `error` as `{:#}` would (every context message, outermost first,
/// joined by `": "`), except that the first quinn connection or stream error in
/// the chain, and everything below it, is replaced by its sanitized
/// [`QuicCloseDescription`]. Returns the description too, for structured log
/// fields; it is `None` (and the text is plain `{:#}`) when the chain holds no
/// quinn error.
pub fn describe_error_chain(error: &anyhow::Error) -> (String, Option<QuicCloseDescription>) {
    let mut parts = Vec::new();
    for cause in error.chain() {
        if let Some(close) = describe_one(cause) {
            parts.push(close.to_string());
            return (parts.join(": "), Some(close));
        }
        parts.push(cause.to_string());
    }
    (format!("{error:#}"), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::{ApplicationClose, ConnectionClose, ConnectionError, ReadError, VarInt};

    fn app_close(code: u32, reason: &[u8]) -> ConnectionError {
        ConnectionError::ApplicationClosed(ApplicationClose {
            error_code: VarInt::from_u32(code),
            reason: reason.to_vec().into(),
        })
    }

    #[test]
    fn application_close_keeps_code_and_reason() {
        let close = describe_connection_error(&app_close(0x2a, b"hub is overloaded"));
        assert_eq!(close.kind, "application_closed");
        assert_eq!(close.code, Some(0x2a));
        assert_eq!(close.code_name, None);
        assert_eq!(close.reason.as_deref(), Some("hub is overloaded"));
        assert_eq!(
            close.to_string(),
            "quic application_closed code=0x2a reason=\"hub is overloaded\""
        );
    }

    /// A gateway's `Hello` refusal is named next to its code, so the status
    /// surface says which refusal it was; an unknown application code is not.
    #[test]
    fn known_hub_refusal_codes_are_named() {
        use crate::control_messages::{HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE, HelloRefusal};
        let refusal = HelloRefusal::TenantMismatch;
        let close = describe_connection_error(&app_close(
            HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE,
            refusal.close_reason().as_bytes(),
        ));
        assert_eq!(
            close.code_name.as_deref(),
            Some("hello_refused_tenant_mismatch")
        );
        assert_eq!(
            close.to_string(),
            "quic application_closed code=0x4852544e (hello_refused_tenant_mismatch) \
             reason=\"hello refused: tenant mismatch\""
        );
        for refusal in HelloRefusal::ALL {
            let close = describe_connection_error(&app_close(refusal.close_code(), b""));
            assert_eq!(close.code_name.as_deref(), Some(refusal.name()));
        }
        // A stream reset carrying the same number is not a connection close.
        let reset = describe_read_error(&ReadError::Reset(VarInt::from_u32(
            HELLO_REFUSED_TENANT_MISMATCH_CLOSE_CODE,
        )));
        assert_eq!(reset.code_name, None);
        assert_eq!(
            describe_connection_error(&app_close(0x2a, b"")).code_name,
            None
        );
    }

    #[test]
    fn empty_reason_is_absent_and_code_zero_is_kept() {
        let close = describe_connection_error(&app_close(0, b""));
        assert_eq!(close.code, Some(0));
        assert_eq!(close.reason, None);
        assert_eq!(close.to_string(), "quic application_closed code=0x0");
    }

    #[test]
    fn transport_close_names_its_code() {
        let close =
            describe_connection_error(&ConnectionError::ConnectionClosed(ConnectionClose {
                error_code: quinn::TransportErrorCode::PROTOCOL_VIOLATION,
                frame_type: None,
                reason: b"bad frame".to_vec().into(),
            }));
        assert_eq!(close.kind, "connection_closed");
        assert_eq!(close.code, Some(0xa));
        assert_eq!(close.code_name.as_deref(), Some("PROTOCOL_VIOLATION"));
        assert_eq!(
            close.to_string(),
            "quic connection_closed code=0xa (PROTOCOL_VIOLATION) reason=\"bad frame\""
        );
    }

    #[test]
    fn codeless_causes_have_stable_kinds() {
        for (error, kind) in [
            (ConnectionError::TimedOut, "timed_out"),
            (ConnectionError::Reset, "reset"),
            (ConnectionError::LocallyClosed, "locally_closed"),
            (ConnectionError::VersionMismatch, "version_mismatch"),
        ] {
            let close = describe_connection_error(&error);
            assert_eq!(close.kind, kind);
            assert_eq!(close.code, None);
            assert_eq!(close.to_string(), format!("quic {kind}"));
        }
    }

    #[test]
    fn stream_errors_describe_the_connection_or_their_own_code() {
        let lost = describe_read_error(&ReadError::ConnectionLost(app_close(7, b"bye")));
        assert_eq!((lost.kind, lost.code), ("application_closed", Some(7)));
        let reset = describe_read_error(&ReadError::Reset(VarInt::from_u32(9)));
        assert_eq!((reset.kind, reset.code), ("stream_reset", Some(9)));
        let stopped = describe_write_error(&quinn::WriteError::Stopped(VarInt::from_u32(3)));
        assert_eq!((stopped.kind, stopped.code), ("stream_stopped", Some(3)));
    }

    #[test]
    fn hostile_reasons_are_escaped_and_bounded() {
        assert_eq!(
            sanitize_reason(b"line\nbreak\x1b[31m \"q\" \\ \xff"),
            "line\\nbreak\\u{1b}[31m \\\"q\\\" \\\\ \u{fffd}"
        );
        assert_eq!(sanitize_reason("a\u{202e}b".as_bytes()), "a\\u{202e}b");
        assert_eq!(
            sanitize_reason("a\u{2028}b\u{2029}c\u{061c}d".as_bytes()),
            "a\\u{2028}b\\u{2029}c\\u{61c}d"
        );
        let long = sanitize_reason(&[b'x'; 4096]);
        assert!(long.ends_with('…'), "{long}");
        assert_eq!(long.len(), MAX_REASON_BYTES + '…'.len_utf8());
        // A cut never splits a multi-byte character.
        let wide = sanitize_reason("é".repeat(400).as_bytes());
        assert!(wide.len() <= MAX_REASON_BYTES + '…'.len_utf8());
        assert!(wide.ends_with('…'));
    }

    #[test]
    fn error_chain_keeps_context_and_replaces_the_quinn_error() {
        let error = anyhow::Error::new(ReadError::ConnectionLost(app_close(
            0x5356_4944,
            b"refused\r\n",
        )))
        .context("read HelloAck reply");
        let (text, close) = describe_error_chain(&error);
        assert_eq!(
            text,
            "read HelloAck reply: quic application_closed code=0x53564944 \
             (svid_not_active) reason=\"refused\\r\\n\""
        );
        assert_eq!(close.map(|c| c.kind), Some("application_closed"));

        let plain = anyhow::anyhow!("inner").context("outer");
        assert_eq!(
            describe_error_chain(&plain),
            ("outer: inner".to_string(), None)
        );
    }
}
