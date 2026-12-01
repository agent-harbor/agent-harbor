// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A log writer that scrubs credentials from every record before it is
//! written (FOBS-AREQ4, specs/Fleet-Observability.md).
//!
//! Call sites already avoid logging credentials, but error text another
//! process sent (a hub's refusal, an upstream's HTTP body) is logged as-is
//! and may echo a token back. Scrubbing at the writer is the one place that
//! covers every event, field and span of a process, so a missed call site
//! cannot leak.
//!
//! Only secrets recognised by their own shape are scrubbed here
//! ([`redact_secret_tokens`]: Agent Harbor tokens, provider keys, JWTs, PEM
//! blocks and the like). The key/value patterns of `redact_secrets` mask
//! everything after `token=` up to whitespace, which in a JSON record is the
//! rest of the line: they would corrupt the record and erase ordinary fields
//! such as `credential = <account name>`. Remote error text that is stored or
//! shown is scrubbed with `redact_secrets` where it is recorded.
//!
//! `tracing_subscriber::fmt` formats each event into one buffer and hands it
//! to the writer with a single `write_all`, so each `write` here sees a whole
//! record and a token never straddles two writes.

use std::io;

use std::borrow::Cow;

use ah_rest_api_contract::redaction::redact_secret_tokens;
use tracing_subscriber::fmt::MakeWriter;

/// Wraps a [`MakeWriter`] so every record it writes passes
/// [`redact_secret_tokens`] first.
#[derive(Clone, Debug)]
pub struct RedactingMakeWriter<M> {
    inner: M,
}

impl<M> RedactingMakeWriter<M> {
    /// Scrub everything `inner` would write.
    pub fn new(inner: M) -> Self {
        Self { inner }
    }
}

impl<'a, M> MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.inner.make_writer(),
        }
    }

    // Forwarded so a level-routing inner writer keeps routing.
    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        RedactingWriter {
            inner: self.inner.make_writer_for(meta),
        }
    }
}

/// The writer [`RedactingMakeWriter`] hands out for one record.
#[derive(Debug)]
pub struct RedactingWriter<W> {
    inner: W,
}

impl<W: io::Write> io::Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // A record is UTF-8 (the formatter writes a `String`); a lossy decode
        // only matters for a foreign writer and still scrubs what it can.
        let text = String::from_utf8_lossy(buf);
        match redact_secret_tokens(&text) {
            // The common case: nothing to scrub, so the record is written
            // byte for byte (not re-encoded from a lossy decode).
            Cow::Borrowed(_) => self.inner.write_all(buf)?,
            Cow::Owned(scrubbed) => self.inner.write_all(scrubbed.as_bytes())?,
        }
        // The caller's whole buffer is consumed, whatever length the
        // scrubbed text has.
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn a_write_reports_the_callers_length_and_writes_scrubbed_text() {
        let mut out = Vec::new();
        let record = b"refused: ahpx_abcdef0123456789 is revoked\n";
        let consumed = RedactingWriter { inner: &mut out }.write(record).expect("write");
        assert_eq!(consumed, record.len());
        let written = String::from_utf8(out).expect("utf-8");
        assert!(!written.contains("ahpx_"), "{written}");
        assert!(written.starts_with("refused: ") && written.ends_with(" is revoked\n"));
    }

    /// A JSON record stays valid JSON with every field intact: only the token
    /// is replaced, not the rest of the line after a `token`/`auth` key.
    #[test]
    fn a_json_record_keeps_its_structure() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("capture lock").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let capture = Capture::default();
        let sink = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(RedactingMakeWriter::new(move || sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                credential = "work-account",
                token_count = 5_u64,
                error = "hub auth: refused ahpx_canary0123456789",
                "remote error"
            );
        });

        let written =
            String::from_utf8(capture.0.lock().expect("capture lock").clone()).expect("utf-8");
        assert!(!written.contains("ahpx_"), "{written}");
        let record: serde_json::Value =
            serde_json::from_str(written.trim_end()).expect("the record is still JSON");
        let fields = &record["fields"];
        assert_eq!(fields["credential"], "work-account", "{written}");
        assert_eq!(fields["token_count"], 5, "{written}");
        assert_eq!(fields["message"], "remote error", "{written}");
        assert_eq!(
            fields["error"], "hub auth: refused [AH_TOKEN_REDACTED]",
            "{written}"
        );
        assert_eq!(record["level"], "WARN", "{written}");
    }

    /// 0.6.18 HF-keyredact: SQLCipher key material never reaches either
    /// written sink. The daemon's log file (JSON records) and the
    /// `ah_hub_perf` journal sink (plain text, no ANSI) both write through
    /// this writer, and the same key-bearing event goes to each. Revert
    /// check: without the key shapes in `redact_secret_tokens`, the key's hex
    /// is in both.
    #[test]
    fn sqlcipher_key_material_reaches_neither_written_sink() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl io::Write for Capture {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("capture lock").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let key_hex = "5c".repeat(32);
        let emit = |key_hex: &str| {
            let statement = format!("PRAGMA key = \"x'{key_hex}'\"");
            tracing::warn!(target: "ah_hub_perf", statement = %statement, "slow statement");
            tracing::error!(
                error = %format!("near \"x'{key_hex}'\": syntax error"),
                "keying failed"
            );
        };

        // The log file: JSON records.
        let file = Capture::default();
        let sink = file.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(RedactingMakeWriter::new(move || sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || emit(&key_hex));
        let written = String::from_utf8(file.0.lock().expect("lock").clone()).expect("utf-8");
        assert_eq!(written.lines().count(), 2, "{written}");
        assert!(
            !written.contains(&key_hex),
            "the log file carries the key: {written}"
        );
        for line in written.lines() {
            serde_json::from_str::<serde_json::Value>(line).expect("each record is still JSON");
        }

        // The journal: the `ah_hub_perf` sink's plain text.
        let journal = Capture::default();
        let sink = journal.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(RedactingMakeWriter::new(move || sink.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || emit(&key_hex));
        let written = String::from_utf8(journal.0.lock().expect("lock").clone()).expect("utf-8");
        assert!(written.contains("slow statement"), "{written}");
        assert!(
            !written.contains(&key_hex),
            "the journal carries the key: {written}"
        );
        assert!(written.contains("REDACTED"), "{written}");
    }

    #[test]
    fn text_without_a_secret_passes_unchanged() {
        let mut out = Vec::new();
        let record = b"INFO daemon_started version=0.6.16\n";
        RedactingWriter { inner: &mut out }.write_all(record).expect("write");
        assert_eq!(out, record);
    }
}
