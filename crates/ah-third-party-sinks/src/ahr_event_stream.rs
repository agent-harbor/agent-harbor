// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ahr_event_stream` plane's production writer (TPWI **M29** unit D2).
//!
//! # What the plane is, and the exact thing that was missing
//!
//! `Plane::AhrEventStream` in the platform's release harness names *"the AHR
//! event stream a session records"* — the per-session `events.ahr` file whose
//! records `ah-rest-server`'s `AhrEventWriterRegistry` appends. Every one of
//! those records carries a payload, and until this unit the payload was
//! `serde_json::to_vec(event)`: the **whole** session event, verbatim, for every
//! session.
//!
//! `platform/specs/Third-Party-Web-Integration.md` §"Data handling, no-store,
//! and redaction" said so, and said precisely what was absent:
//!
//! > **AHR recordings — NOT ENFORCED.** […] There is still **no tag type** on a
//! > third-party payload whose only constructor takes the trust class, which is
//! > what would make an untagged third-party payload unrepresentable rather than
//! > merely discouraged.
//!
//! [`AhrEventSummary`] is that type, and [`event_stream_payload`] is the one
//! function the AHR event-stream writer now builds its payload through. For a
//! trusted-local session it returns the serialized event **byte for byte** — so
//! nothing about a first-party recording changes — and for a session under a
//! third-party grant it returns a summary: the record's own tag, its index, a
//! digested correlation id, and the event's **length and SHA-256**. There is no
//! third branch, and there is no field on the summary that can hold an event
//! byte.
//!
//! # Why the storage half was already enforced and this is a different half
//!
//! The spec's own paragraph distinguishes them. The *storage* half — a
//! session's full LLM traffic kept in its AHR file — was closed by TPWI M20
//! deliverable 1:
//! [`AhrTrafficCapture`](ah_config_types::monitoring::AhrTrafficCapture)'s only
//! constructor takes the trusted-local witness, so a granted session cannot hold
//! one and the launcher refuses it with `ahr_raw_body_capture_forbidden`. The
//! half that stayed open is the *event stream itself*: the ordinary
//! `SessionEvent` records, which are written in every session whatever the
//! traffic capture is set to, and which carry agent messages, tool results and
//! `LlmRequest.response_summary` — built from verbatim provider bytes.
//!
//! [`AhrEventStreamSink`] carries both halves in its constructors, the way
//! [`crate::request_capture::RequestCaptureSink`] does:
//!
//! | surface | who may call it | what reaches the disk |
//! |---|---|---|
//! | [`AhrEventStreamSink::raw_traffic`] + [`AhrEventStreamSink::append_event_body`] | a holder of an [`AhrTrafficCapture`], whose only constructor takes the trusted-local witness | the event payload, verbatim |
//! | [`AhrEventStreamSink::redacted`] + [`AhrEventStreamSink::append_event_summary`] | any session | one [`AhrEventSummary`] line |
//!
//! # Why the summary carries the tag as a `u8` rather than a named kind
//!
//! Because the AHR format already owns that taxonomy
//! (`ah_recorder::format::session_event_kind_tag`, whose doc comment says every
//! writer of session-event payloads into an AHR file uses that one mapping), and
//! a second enumeration of it here would be a transcription that drifts. A `u8`
//! is also structurally incapable of carrying a payload, which is the property
//! this whole module is about — so the field that is *not* duplicated is also
//! the field that needs no argument about its safety.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_config_types::monitoring::{AhrTrafficCapture, RAW_BODY_CAPTURE_FORBIDDEN_ID};
use ah_config_types::session_trust::SessionTrustClass;

use crate::{digested_identifier, sha256_hex};

/// Why the event-stream sink refused.
///
/// No variant carries caller bytes, for the reason
/// [`crate::request_capture::CaptureRefusal`] does not: the platform's release
/// harness scans every refusal a run rendered for its sentinel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EventStreamRefusal {
    /// The payload-bearing append was reached on a sink that is not
    /// payload-bearing.
    ///
    /// Named after the published refusal id (`ahr_raw_body_capture_forbidden`),
    /// which is the id M20 deliverable 1 already refuses the AHR raw-body
    /// capture with, so one grep finds both halves.
    RawBodyCaptureForbidden {
        /// The id of the trust class this surface is **unreachable for** —
        /// always `third-party-no-store`. See
        /// [`crate::request_capture::CaptureRefusal::PlaintextWriterForbidden`]
        /// for why it is a constant and not the calling session's class.
        trust_class: &'static str,
    },
    /// The sink's file could not be prepared, appended to or read.
    ///
    /// The detail is a path-and-errno string this module built.
    Io(String),
}

impl std::fmt::Display for EventStreamRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RawBodyCaptureForbidden { trust_class } => write!(
                f,
                "{RAW_BODY_CAPTURE_FORBIDDEN_ID}: the payload-bearing AHR event-stream writer is \
                 unreachable for a `{trust_class}` session"
            ),
            Self::Io(detail) => {
                write!(f, "the AHR event stream could not be reached: {detail}")
            }
        }
    }
}

impl std::error::Error for EventStreamRefusal {}

/// What an accepted append wrote.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventWriteKind {
    /// The event payload, verbatim.
    Payload,
    /// One [`AhrEventSummary`] line.
    SummaryOnly,
}

/// What one accepted append did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventReceipt {
    /// Which kind of write it was.
    pub kind: EventWriteKind,
    /// How many bytes the record occupied, terminator included.
    pub bytes_written: u64,
}

/// A session's AHR event-stream sink.
#[derive(Debug)]
pub struct AhrEventStreamSink {
    path: PathBuf,
    /// Whether [`Self::append_event_body`] is reachable. Set only by
    /// [`Self::raw_traffic`], which cannot be called without a capability value
    /// a granted session cannot construct — so it records which constructor
    /// ran rather than being a parameter.
    payload_bearing: bool,
}

impl AhrEventStreamSink {
    /// The payload-bearing sink.
    ///
    /// Takes the capability by reference and ignores its byte cap: the cap is
    /// the *proxy's* accounting (`llm_api_proxy::traffic_capture` charges
    /// against it per exchange) and duplicating it here would be a second
    /// budget that disagrees with the first. What this constructor takes from
    /// the capability is the **permission**, which is the thing a granted
    /// session cannot obtain.
    #[must_use]
    pub fn raw_traffic(_capability: &AhrTrafficCapture, path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            payload_bearing: true,
        }
    }

    /// The redacted sink. Reachable in any session, because an event stream a
    /// granted session writes **nothing** to would make every later absence
    /// from it vacuous — the empty sweep §"Data handling" rejects by name.
    #[must_use]
    pub fn redacted(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            payload_bearing: false,
        }
    }

    /// Where this sink writes.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether [`Self::append_event_body`] will be accepted.
    #[must_use]
    pub fn is_payload_bearing(&self) -> bool {
        self.payload_bearing
    }

    /// Append one event payload verbatim.
    ///
    /// Refused with [`EventStreamRefusal::RawBodyCaptureForbidden`] unless this
    /// sink was built by [`Self::raw_traffic`], and the refused path writes
    /// nothing.
    pub fn append_event_body(&self, payload: &[u8]) -> Result<EventReceipt, EventStreamRefusal> {
        if !self.payload_bearing {
            return Err(EventStreamRefusal::RawBodyCaptureForbidden {
                trust_class: SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            });
        }
        let bytes_written = self.append_bytes(payload)?;
        Ok(EventReceipt {
            kind: EventWriteKind::Payload,
            bytes_written,
        })
    }

    /// Append one summary record.
    ///
    /// Accepted on either sink, and with no trust-class comparison: the summary
    /// cannot contain an event byte whoever writes it, so a comparison would
    /// guard nothing and would be deletable.
    pub fn append_event_summary(
        &self,
        summary: &AhrEventSummary,
    ) -> Result<EventReceipt, EventStreamRefusal> {
        let bytes_written = self.append_bytes(summary.render().as_bytes())?;
        Ok(EventReceipt {
            kind: EventWriteKind::SummaryOnly,
            bytes_written,
        })
    }

    /// Every byte this sink holds, with the number of records beside it.
    ///
    /// Lossy UTF-8, because an AHR event payload is caller bytes and a reader
    /// that refused to look at a non-UTF-8 record would report a clean stream
    /// for the one record most likely to be hiding something.
    pub fn read_everything(&self) -> Result<(String, usize), EventStreamRefusal> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let contents = String::from_utf8_lossy(&bytes).into_owned();
                let records = contents.lines().filter(|line| !line.trim().is_empty()).count();
                Ok((contents, records))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), 0)),
            Err(error) => Err(EventStreamRefusal::Io(format!(
                "read {}: {error}",
                self.path.display()
            ))),
        }
    }

    fn append_bytes(&self, payload: &[u8]) -> Result<u64, EventStreamRefusal> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                EventStreamRefusal::Io(format!("create {}: {error}", parent.display()))
            })?;
        }
        let mut file =
            std::fs::OpenOptions::new().create(true).append(true).open(&self.path).map_err(
                |error| EventStreamRefusal::Io(format!("open {}: {error}", self.path.display())),
            )?;
        file.write_all(payload).map_err(|error| {
            EventStreamRefusal::Io(format!("write {}: {error}", self.path.display()))
        })?;
        file.write_all(b"\n").map_err(|error| {
            EventStreamRefusal::Io(format!("write {}: {error}", self.path.display()))
        })?;
        // The plane's claim is that the record is on the disk. See
        // `request_capture`'s identical note.
        file.sync_all().map_err(|error| {
            EventStreamRefusal::Io(format!("sync {}: {error}", self.path.display()))
        })?;
        Ok(payload.len() as u64 + 1)
    }
}

/// One AHR event-stream record that carries no event byte.
///
/// Every field is the record's own tag, an index, a digested identifier, a
/// length, a digest or a timestamp. There is no field of any other kind, so
/// "this record carries no payload" is a property of the struct.
///
/// # Why `#[non_exhaustive]`
///
/// Because without it the claim below — that [`Self::of`] is the **only**
/// constructor — is a convention rather than a property. The fields are `pub`
/// so the platform harness and the detector tests can read a digest and a
/// length back off a record, and public fields on an exhaustive struct are a
/// second constructor: any crate outside this one could write
/// `AhrEventSummary { correlation_digest: <the raw event>, .. }` and reach
/// exactly the state mutation arm A1 of D2's measurement plants by editing
/// `of`. `#[non_exhaustive]` keeps the reads and removes that constructor, so
/// `of` is the only way in from outside and the digesting it does is not
/// bypassable. It also makes [`Self::render`]'s "nothing here needs escaping"
/// true rather than merely intended: a free-form `correlation_digest` set by a
/// struct literal could carry a `"`.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct AhrEventSummary {
    /// The id of the trust class the summary was built under.
    pub trust_class: &'static str,
    /// The AHR record's own event-kind tag, as
    /// `ah_recorder::format::session_event_kind_tag` produced it.
    pub event_tag: u8,
    /// The record's index in the session's event stream.
    pub event_index: u32,
    /// The correlation identifier — the session id, the exchange id, whatever
    /// the writer joins on — digested.
    ///
    /// Digested rather than written because a credential can be inside an
    /// identifier's grammar, which is the measured reason the relay's
    /// `{client_id}` path segment is digested rather than quoted.
    pub correlation_digest: String,
    /// The serialized event's length in bytes.
    pub body_len: u64,
    /// The serialized event's SHA-256, in lowercase hex.
    pub body_sha256_hex: String,
}

impl AhrEventSummary {
    /// Build the summary for `serialized_event` under `class`.
    ///
    /// **The only constructor, and it takes the trust class.** That is the
    /// construction the published spec names as missing. `serialized_event` is
    /// consumed into a length and a SHA-256 before this function returns, and no
    /// field can hold a byte of it, so a caller cannot produce a summary that
    /// contains the event — and cannot produce one that is untagged.
    ///
    /// Infallible on purpose: a fallible constructor would give a caller an
    /// error path to take instead, and the shortest way past an error path is to
    /// write the event unredacted.
    ///
    /// # Why there is no timestamp field
    ///
    /// Because the AHR record that carries this payload already has one — the
    /// `RecAgentEvent` header's `ts_ns` — and a second clock reading here would
    /// be redundant *and* wrong in a way that was measured rather than guessed:
    /// `AhrEventWriterRegistry::write_event_once` decides whether a replayed
    /// event is the one already on disk by comparing the payload byte for byte
    /// against a freshly built one. A wall-clock field would make every replay
    /// a payload mismatch, which that function raises as a hard integrity
    /// error. The summary is therefore a **pure function** of the class, the
    /// tag, the index, the correlation id and the event bytes.
    #[must_use]
    pub fn of(
        class: &SessionTrustClass,
        event_tag: u8,
        event_index: u32,
        correlation_id: &str,
        serialized_event: &[u8],
    ) -> Self {
        Self {
            trust_class: class.id(),
            event_tag,
            event_index,
            correlation_digest: digested_identifier(correlation_id),
            body_len: serialized_event.len() as u64,
            body_sha256_hex: sha256_hex(serialized_event),
        }
    }

    /// The summary as one line, rendered by hand over enumerable arguments.
    ///
    /// Every interpolated value is a digest of fixed width, a number, or one of
    /// the two trust-class ids, so there is nothing to escape — a consequence of
    /// there being no free-form field rather than a property of this `format!`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            r#"{{"type":"ahr_event_summary","trust_class":"{}","event_tag":{},"event_index":{},"correlation_digest":"{}","body_len":{},"body_sha256":"{}"}}"#,
            self.trust_class,
            self.event_tag,
            self.event_index,
            self.correlation_digest,
            self.body_len,
            self.body_sha256_hex,
        )
    }
}

/// The AHR event-stream payload for one serialized session event, under
/// `class`.
///
/// **This is the function the production AHR event-stream writer builds its
/// payload through** (`ah_rest_server::ahr_events::session_event_to_record`), so
/// the boundary is on the write path rather than beside it.
///
/// * `SessionTrustClass::TrustedLocal` → `serialized_event`, **byte for byte**.
///   A first-party recording is unchanged by this unit, which is asserted rather
///   than asserted-by-inspection: see
///   `the_trusted_local_payload_is_the_serialized_event_byte_for_byte`.
/// * `SessionTrustClass::ThirdPartyNoStore` → [`AhrEventSummary::render`].
///
/// There is no third arm, and the `match` has no wildcard: a third trust class
/// would fail to compile here rather than silently taking the verbatim branch.
///
/// It is a **pure function** of its arguments — see [`AhrEventSummary::of`]'s
/// note on why there is no timestamp — because
/// `ah_rest_server::ahr_events::AhrEventWriterRegistry::write_event_once`
/// compares a replayed event's payload byte for byte against a freshly built
/// one and raises a hard integrity error when they differ.
#[must_use]
pub fn event_stream_payload(
    class: &SessionTrustClass,
    event_tag: u8,
    event_index: u32,
    correlation_id: &str,
    serialized_event: &[u8],
) -> Vec<u8> {
    match class {
        SessionTrustClass::TrustedLocal(_) => serialized_event.to_vec(),
        SessionTrustClass::ThirdPartyNoStore(_) => AhrEventSummary::of(
            class,
            event_tag,
            event_index,
            correlation_id,
            serialized_event,
        )
        .render()
        .into_bytes(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::session_trust::ThirdPartyGrantPresence;

    fn trusted_local() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
    }

    fn third_party() -> SessionTrustClass {
        SessionTrustClass::for_session(ThirdPartyGrantPresence::Present)
    }

    /// The payload-bearing sink really writes, and the bytes read back.
    #[test]
    fn the_payload_bearing_sink_persists_the_event_it_was_handed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let class = trusted_local();
        let witness = class.trusted_local().expect("trusted-local witness");
        let capability = AhrTrafficCapture::for_trusted_local(witness, 4096);
        let sink = AhrEventStreamSink::raw_traffic(&capability, dir.path().join("events.jsonl"));
        assert!(sink.is_payload_bearing());

        let payload = br#"{"kind":"agentMessage","content":"operator-artifact-body"}"#;
        let receipt = sink.append_event_body(payload).expect("accepted");
        assert_eq!(receipt.kind, EventWriteKind::Payload);
        assert_eq!(receipt.bytes_written, payload.len() as u64 + 1);

        let (everything, records) = sink.read_everything().expect("read back");
        assert_eq!(records, 1);
        assert!(everything.contains("operator-artifact-body"));
    }

    /// One variable changed — the constructor — and the same append is refused,
    /// leaving no file; the summary append on the same sink is accepted.
    #[test]
    fn the_redacted_sink_refuses_the_body_append_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("events.jsonl");
        let sink = AhrEventStreamSink::redacted(&path);
        assert!(!sink.is_payload_bearing());

        let refusal = sink
            .append_event_body(br#"{"content":"SENTINEL-event"}"#)
            .expect_err("the body append must be refused");
        assert_eq!(
            refusal,
            EventStreamRefusal::RawBodyCaptureForbidden {
                trust_class: SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            }
        );
        assert!(!path.exists(), "a refused body append must leave no file");
        assert!(!refusal.to_string().contains("SENTINEL-event"));
        assert!(refusal.to_string().contains(RAW_BODY_CAPTURE_FORBIDDEN_ID));

        // POSITIVE CONTROL in the same test.
        let class = third_party();
        let summary = AhrEventSummary::of(
            &class,
            3,
            7,
            "session-1",
            br#"{"content":"SENTINEL-event"}"#,
        );
        let receipt = sink.append_event_summary(&summary).expect("accepted");
        assert_eq!(receipt.kind, EventWriteKind::SummaryOnly);
        let (everything, records) = sink.read_everything().expect("read back");
        assert_eq!(records, 1);
        assert!(!everything.contains("SENTINEL-event"));
        assert!(everything.contains(&sha256_hex(br#"{"content":"SENTINEL-event"}"#)));
    }

    /// The summary is about **this** event and contains none of it. Both legs,
    /// because they fail independently.
    #[test]
    fn the_summary_carries_the_events_digest_and_length_and_not_the_event() {
        let class = third_party();
        let event = br#"{"llmRequest":{"responseSummary":"SENTINEL-abc"}}"#;
        let summary = AhrEventSummary::of(&class, 5, 11, "exchange-SENTINEL-abc", event);

        assert_eq!(summary.body_len, event.len() as u64);
        assert_eq!(summary.body_sha256_hex, sha256_hex(event));
        assert_eq!(summary.event_tag, 5);
        assert_eq!(summary.event_index, 11);
        assert_eq!(
            summary.trust_class,
            SessionTrustClass::THIRD_PARTY_NO_STORE_ID
        );

        let rendered = summary.render();
        assert!(!rendered.contains("SENTINEL-abc"));
        assert!(rendered.contains(&sha256_hex(event)));
        assert!(rendered.contains(&format!("\"body_len\":{}", event.len())));
        assert!(rendered.contains(&digested_identifier("exchange-SENTINEL-abc")));
    }

    /// The trusted-local payload is the serialized event byte for byte.
    ///
    /// This is the assertion that makes the production wiring safe to land: the
    /// AHR event-stream writer now calls [`event_stream_payload`] for **every**
    /// session, so a first-party recording changing by one byte would be a
    /// regression in every existing AHR consumer.
    #[test]
    fn the_trusted_local_payload_is_the_serialized_event_byte_for_byte() {
        let event = br#"{"kind":"toolResult","content":"SENTINEL-verbatim"}"#;
        let payload = event_stream_payload(&trusted_local(), 0, 1, "session-1", event);
        assert_eq!(payload, event.to_vec());

        // ONE VARIABLE CHANGED: the same event under a grant is the summary,
        // and the summary does not carry the event.
        let granted = event_stream_payload(&third_party(), 0, 1, "session-1", event);
        assert_ne!(granted, event.to_vec());
        let granted_text = String::from_utf8(granted).expect("the summary is UTF-8");
        assert!(!granted_text.contains("SENTINEL-verbatim"));
        assert!(granted_text.contains(&sha256_hex(event)));
        assert!(granted_text.contains("\"type\":\"ahr_event_summary\""));
    }

    /// The payload is a **pure function** of its arguments, in both classes.
    ///
    /// This is not a style assertion. `write_event_once` decides whether a
    /// replayed event is already on disk by comparing the payload byte for byte
    /// against a freshly built one, and raises a hard integrity error when they
    /// differ — so a payload that varied between two calls with the same
    /// arguments would turn every crash-recovery replay of a granted session
    /// into an integrity failure.
    #[test]
    fn the_payload_is_a_pure_function_of_its_arguments() {
        let event = br#"{"kind":"toolResult","content":"SENTINEL-pure"}"#;
        for class in [trusted_local(), third_party()] {
            let first = event_stream_payload(&class, 2, 9, "session-1", event);
            let second = event_stream_payload(&class, 2, 9, "session-1", event);
            assert_eq!(first, second, "the payload must not vary between calls");
        }
        // NEGATIVE CONTROL: a different index really does change the granted
        // payload, so the equality above is not a function that ignores its
        // arguments.
        assert_ne!(
            event_stream_payload(&third_party(), 2, 9, "session-1", event),
            event_stream_payload(&third_party(), 2, 10, "session-1", event)
        );
    }

    /// An empty event serializes to a summary that is still about it, so the
    /// digest field is never left blank for an edge-case payload.
    #[test]
    fn an_empty_event_still_produces_a_summary_about_it() {
        let summary = AhrEventSummary::of(&third_party(), 0, 0, "", b"");
        assert_eq!(summary.body_len, 0);
        assert_eq!(summary.body_sha256_hex, sha256_hex(b""));
        assert!(summary.render().contains(&sha256_hex(b"")));
    }
}
