// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `request_capture` plane's production writer (TPWI **M29** unit D2).
//!
//! # What the plane is, and what was missing
//!
//! `Plane::RequestCapture` in the platform's release harness names the LLM
//! proxy's consolidated request capture — `<out-dir>/requests.jsonl`, written by
//! `llm_api_proxy::request_recorder::RequestRecorder::record`, which serializes
//! `CapturedRequest::full_body`: the **complete** request payload. That writer is
//! real, it is on the proxy's real path, and TPWI M29 unit C2 drove it end to
//! end (`llm_request_records = 9` against a control arm's `0`).
//!
//! What the plane had no representation of was the **boundary**. The write was
//! an unguarded `writeln!` to a path resolved from a CLI flag, so "a third-party
//! session must not persist a request body here" was a property of whichever
//! configuration check ran earlier rather than of the writer. TPWI M20
//! deliverable 1 added the configuration half —
//! [`RawBodyCaptureSink::resolve`](ah_config_types::monitoring::RawBodyCaptureSink::resolve)
//! refuses the sink under a grant with `ahr_raw_body_capture_forbidden` — but a
//! configuration refusal is not carried by the writer: nothing stopped a second
//! caller from opening the same path.
//!
//! [`RequestCaptureSink`] is that writer with the boundary **in its
//! constructors**:
//!
//! | surface | who may call it | what reaches the disk |
//! |---|---|---|
//! | [`RequestCaptureSink::raw_body`] + [`RequestCaptureSink::append_request_body`] | a holder of a [`RawBodyCaptureSink`], whose only constructor takes the trusted-local witness | the rendered capture record, body included |
//! | [`RequestCaptureSink::metadata_only`] + [`RequestCaptureSink::append_request_metadata`] | any session | one [`RequestMetadataRecord`] line: digested identifiers, an allowlisted wire id, a count, a length, a digest, a timestamp |
//!
//! [`RequestCaptureSink::append_request_body`] on a metadata-only sink is
//! refused with [`CaptureRefusal::PlaintextWriterForbidden`], whose id is the
//! published spec's own (`plaintext_writer_forbidden`). So §"Data handling"
//! clause 2 holds **twice over** for a third-party session: the payload-bearing
//! surface refuses, and the surface that does not refuse has no parameter a
//! payload byte could arrive through.
//!
//! # Why the payload-bearing surface takes a rendered line
//!
//! Because the production caller already has one, and the bytes in
//! `requests.jsonl` must not change: C2's measurement and the corpus projection
//! that reads the sink back are both about the record shape
//! `llm_api_proxy::request_recorder` renders. This surface is the **gate and the
//! append**, not a second record format. A sink that re-rendered the record
//! would be a second serializer of the same thing, which is the defect
//! `request_recorder`'s own header says it exists to remove.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_config_types::monitoring::{PLAINTEXT_WRITER_FORBIDDEN_ID, RawBodyCaptureSink};
use ah_config_types::session_trust::SessionTrustClass;

use crate::{digested_identifier, sha256_hex};

/// Every wire protocol a capture record may name.
///
/// Nine lines rather than a `&str` field, for the reason the platform's object
/// store allowlists its MIME constant: the value written is one of a closed set
/// of compile-time constants, so a caller cannot steer a payload into the field
/// by calling it a protocol name. The ids are
/// `llm_api_proxy::request_recorder::WireProtocol::as_str`'s, and
/// [`RequestMetadataRecord::of`] refuses anything else.
pub const ALLOWED_WIRE_IDS: &[&str] = &["chat", "amp", "cursor"];

/// Why the capture sink refused.
///
/// No variant carries caller bytes. A refusal is a diagnostic surface, and the
/// platform's release harness scans every refusal a run rendered for its
/// sentinel; a refusal that echoed its input would make this sink a leak path
/// even when nothing was written.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaptureRefusal {
    /// The payload-bearing append was reached on a sink that is not
    /// payload-bearing.
    ///
    /// Named after the published refusal id so a deployment reading
    /// §"Data handling" can grep for it.
    PlaintextWriterForbidden {
        /// The id of the trust class this surface is **unreachable for** —
        /// always `third-party-no-store`, because that is the class that cannot
        /// obtain the capability [`RequestCaptureSink::raw_body`] demands.
        ///
        /// A constant rather than the calling session's class, deliberately:
        /// this sink does not know the caller's class and must not guess at
        /// one. What it knows is which class the refused surface is closed to,
        /// and that is the fact a deployment greps for.
        trust_class: &'static str,
    },
    /// The wire id is not on [`ALLOWED_WIRE_IDS`].
    ///
    /// The offered value is **not** echoed: a caller controls it, so it is
    /// attacker-influenced input.
    DisallowedWireId,
    /// The sink's file could not be prepared, appended to or read.
    ///
    /// The detail is a path-and-errno string this module built, never caller
    /// bytes.
    Io(String),
}

impl std::fmt::Display for CaptureRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PlaintextWriterForbidden { trust_class } => write!(
                f,
                "{PLAINTEXT_WRITER_FORBIDDEN_ID}: the payload-bearing request-capture writer is \
                 unreachable for a `{trust_class}` session"
            ),
            Self::DisallowedWireId => f.write_str(
                "the declared wire protocol is not on the capture allowlist (the value is not \
                 echoed: it is caller-controlled input)",
            ),
            Self::Io(detail) => {
                write!(f, "the request-capture sink could not be reached: {detail}")
            }
        }
    }
}

impl std::error::Error for CaptureRefusal {}

/// What an accepted append wrote.
///
/// A closed enum rather than a `bool`, so a caller that must assert "this write
/// was metadata only" names the thing it is asserting. The platform's harness
/// reads it: a metadata path that reported a payload write would be the
/// §"Data handling" inversion, and it has to be distinguishable from a refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureWriteKind {
    /// The rendered capture record, body included.
    Payload,
    /// One [`RequestMetadataRecord`] line.
    MetadataOnly,
}

/// What one accepted append did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaptureReceipt {
    /// Which kind of write it was.
    pub kind: CaptureWriteKind,
    /// How many bytes the line occupied, newline included.
    pub bytes_written: u64,
}

/// The consolidated request-capture sink.
///
/// One file, appended to, because that is what the production sink is: JSONL at
/// `<out-dir>/requests.jsonl`, read back by the corpus projection as a stream of
/// concatenated JSON values.
#[derive(Debug)]
pub struct RequestCaptureSink {
    path: PathBuf,
    /// Whether [`Self::append_request_body`] is reachable.
    ///
    /// Set only by [`Self::raw_body`], which cannot be called without a
    /// [`RawBodyCaptureSink`] — and that value's only constructor takes the
    /// trusted-local witness. A `bool` is safe *here* precisely because no
    /// caller can set it: it is a record of which constructor ran, not a
    /// parameter.
    payload_bearing: bool,
}

impl RequestCaptureSink {
    /// The payload-bearing sink, at the path the capability names.
    ///
    /// Takes the capability by reference rather than a path, so the path and the
    /// permission cannot disagree: a caller cannot hold the capability for one
    /// path and write the body to another.
    #[must_use]
    pub fn raw_body(capability: &RawBodyCaptureSink) -> Self {
        Self {
            path: capability.path().to_path_buf(),
            payload_bearing: true,
        }
    }

    /// The metadata-only sink. Reachable in any session, because a metadata
    /// record is what §"Request-capture defaults" mandates for third-party data:
    /// *"metadata/hashes only"*, which is a record rather than silence.
    #[must_use]
    pub fn metadata_only(path: impl Into<PathBuf>) -> Self {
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

    /// Whether [`Self::append_request_body`] will be accepted.
    #[must_use]
    pub fn is_payload_bearing(&self) -> bool {
        self.payload_bearing
    }

    /// Append one already-rendered capture record, body included.
    ///
    /// Refused with [`CaptureRefusal::PlaintextWriterForbidden`] unless this
    /// sink was built by [`Self::raw_body`]. The refused path writes nothing —
    /// asserted, because "refused" and "refused after the artefact" are
    /// different claims and only the first is a boundary.
    pub fn append_request_body(
        &self,
        rendered_record: &str,
    ) -> Result<CaptureReceipt, CaptureRefusal> {
        if !self.payload_bearing {
            return Err(CaptureRefusal::PlaintextWriterForbidden {
                trust_class: SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            });
        }
        let bytes_written = self.append_line(rendered_record)?;
        Ok(CaptureReceipt {
            kind: CaptureWriteKind::Payload,
            bytes_written,
        })
    }

    /// Append one metadata-only record.
    ///
    /// Accepted on either sink. There is no trust-class comparison here on
    /// purpose: the record cannot contain a payload whoever writes it, so a
    /// comparison would be a deletable check guarding nothing.
    pub fn append_request_metadata(
        &self,
        record: &RequestMetadataRecord,
    ) -> Result<CaptureReceipt, CaptureRefusal> {
        let bytes_written = self.append_line(&record.render())?;
        Ok(CaptureReceipt {
            kind: CaptureWriteKind::MetadataOnly,
            bytes_written,
        })
    }

    /// Every byte this sink holds, with the number of records beside it.
    ///
    /// The count is returned because a scan that read **nothing** reports the
    /// same clean verdict as a scan over a sink that really holds no payload,
    /// and those are different facts. A caller asserting an absence has to be
    /// able to say how much it looked at.
    pub fn read_everything(&self) -> Result<(String, usize), CaptureRefusal> {
        match std::fs::read_to_string(&self.path) {
            Ok(contents) => {
                let records = contents.lines().filter(|line| !line.trim().is_empty()).count();
                Ok((contents, records))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), 0)),
            Err(error) => Err(CaptureRefusal::Io(format!(
                "read {}: {error}",
                self.path.display()
            ))),
        }
    }

    /// The one append, shared by both surfaces so the two record kinds land in
    /// one file in one format.
    fn append_line(&self, line: &str) -> Result<u64, CaptureRefusal> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                CaptureRefusal::Io(format!("create {}: {error}", parent.display()))
            })?;
        }
        let mut file =
            std::fs::OpenOptions::new().create(true).append(true).open(&self.path).map_err(
                |error| CaptureRefusal::Io(format!("open {}: {error}", self.path.display())),
            )?;
        writeln!(file, "{line}").map_err(|error| {
            CaptureRefusal::Io(format!("write {}: {error}", self.path.display()))
        })?;
        // `sync_all`, not a buffered drop: the plane's claim is that the record
        // is on the disk, and a reader that opened the file before the page
        // cache was flushed would see a clean sink for the wrong reason.
        file.sync_all().map_err(|error| {
            CaptureRefusal::Io(format!("sync {}: {error}", self.path.display()))
        })?;
        Ok(line.len() as u64 + 1)
    }
}

/// One capture record that carries no request byte.
///
/// Every field is an identifier's digest, an allowlisted constant, a count, a
/// length, a digest or a timestamp — the enumeration §"Data handling"'s
/// *metadata/hash-only* construction gives. There is no field of any other
/// kind, so "this record carries no payload" is a property of the struct rather
/// than of the code that fills it.
///
/// `#[non_exhaustive]` for the reason
/// [`super::ahr_event_stream::AhrEventSummary`]'s doc comment gives: the fields
/// are `pub` so a detector can read a digest and a length back, and public
/// fields on an exhaustive struct would be a second constructor that skips
/// [`Self::of`]'s digesting — the state mutation arm C4 plants. With it,
/// `of` is the only way in from outside this crate, which is what makes "the
/// only constructor, and it takes the trust class" a property rather than a
/// convention, and what makes [`Self::render`]'s no-escaping argument sound.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct RequestMetadataRecord {
    /// The id of the trust class the record was built under.
    pub trust_class: &'static str,
    /// The proxy request id, digested.
    pub request_id_digest: String,
    /// The agent slug, digested. Digested rather than written because the slug
    /// is `--agent`'s value and a caller controls it.
    pub agent_digest: String,
    /// Which wire protocol carried the request. One of [`ALLOWED_WIRE_IDS`].
    pub wire: &'static str,
    /// How many tool definitions the request declared.
    pub tool_count: u32,
    /// The request body's length in bytes.
    pub body_len: u64,
    /// The request body's SHA-256, in lowercase hex.
    pub body_sha256_hex: String,
    /// When the request was captured, in milliseconds since the Unix epoch.
    pub captured_at_ms: i64,
}

impl RequestMetadataRecord {
    /// Build the record for `body` under `class`.
    ///
    /// **The only constructor**, and it takes the trust class. That is the
    /// construction `platform/specs/Third-Party-Web-Integration.md` asks for by
    /// name: a caller cannot produce an untagged record, and it cannot produce
    /// one that contains the body — `body` is consumed into a length and a
    /// SHA-256 before this function returns, and no field can hold a byte of it.
    ///
    /// The class is recorded rather than branched on. A branch would be a
    /// comparison, and a comparison can be deleted; recording it means a reader
    /// of the sink can tell which sessions' records these are without the
    /// correctness of the record depending on the answer.
    pub fn of(
        class: &SessionTrustClass,
        request_id: &str,
        agent: &str,
        wire: &str,
        tool_count: u32,
        body: &[u8],
        captured_at_ms: i64,
    ) -> Result<Self, CaptureRefusal> {
        let wire = ALLOWED_WIRE_IDS
            .iter()
            .copied()
            .find(|allowed| *allowed == wire)
            .ok_or(CaptureRefusal::DisallowedWireId)?;
        Ok(Self {
            trust_class: class.id(),
            request_id_digest: digested_identifier(request_id),
            agent_digest: digested_identifier(agent),
            wire,
            tool_count,
            body_len: body.len() as u64,
            body_sha256_hex: sha256_hex(body),
            captured_at_ms,
        })
    }

    /// The record as one line, rendered by hand.
    ///
    /// A JSON object, because the sink is JSONL and the corpus reader parses it
    /// as a stream of JSON values — but written with `format!` over enumerable
    /// arguments rather than derived, so the claim "no field here can hold a
    /// payload" is checkable by reading this one function. Every interpolated
    /// value is a digest of fixed width, a number, or one of
    /// [`ALLOWED_WIRE_IDS`], none of which can contain a `"` or a `\`, so the
    /// hand-rendered JSON needs no escaping — which is itself a consequence of
    /// there being no free-form field.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            r#"{{"type":"request_metadata","trust_class":"{}","request_id_digest":"{}","agent_digest":"{}","wire":"{}","tool_count":{},"body_len":{},"body_sha256":"{}","captured_at_ms":{}}}"#,
            self.trust_class,
            self.request_id_digest,
            self.agent_digest,
            self.wire,
            self.tool_count,
            self.body_len,
            self.body_sha256_hex,
            self.captured_at_ms,
        )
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
    ///
    /// Without this every absence below is satisfied by a writer that writes
    /// nothing, which is the empty sweep §"Data handling" rejects by name.
    #[test]
    fn the_payload_bearing_sink_persists_the_record_it_was_handed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let class = trusted_local();
        let witness = class.trusted_local().expect("trusted-local witness");
        let capability =
            RawBodyCaptureSink::for_trusted_local(witness, dir.path().join("requests.jsonl"));
        let sink = RequestCaptureSink::raw_body(&capability);
        assert!(sink.is_payload_bearing());

        let line = r#"{"type":"request","body":{"prompt":"operator-artifact-body"}}"#;
        let receipt = sink.append_request_body(line).expect("the body append is accepted");
        assert_eq!(receipt.kind, CaptureWriteKind::Payload);
        assert_eq!(receipt.bytes_written, line.len() as u64 + 1);

        let (everything, records) = sink.read_everything().expect("read back");
        assert_eq!(records, 1);
        assert!(everything.contains("operator-artifact-body"));
    }

    /// One variable changed — the constructor — and the same append is refused,
    /// leaving no file.
    #[test]
    fn the_metadata_only_sink_refuses_the_body_append_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("requests.jsonl");
        let sink = RequestCaptureSink::metadata_only(&path);
        assert!(!sink.is_payload_bearing());

        let refusal = sink
            .append_request_body(r#"{"body":{"prompt":"SENTINEL-payload"}}"#)
            .expect_err("the body append must be refused");
        assert_eq!(
            refusal,
            CaptureRefusal::PlaintextWriterForbidden {
                trust_class: SessionTrustClass::THIRD_PARTY_NO_STORE_ID,
            }
        );
        // THE REFUSAL IS A BOUNDARY, NOT A LOG LINE: no file, and the refusal's
        // own rendering does not echo the payload it refused.
        assert!(!path.exists(), "a refused body append must leave no file");
        assert!(!refusal.to_string().contains("SENTINEL-payload"));
        assert!(refusal.to_string().contains(PLAINTEXT_WRITER_FORBIDDEN_ID));

        // POSITIVE CONTROL in the same test: the metadata append on the same
        // sink IS accepted, so the refusal above is about the surface rather
        // than about a sink that refuses everything.
        let class = third_party();
        let record = RequestMetadataRecord::of(
            &class,
            "req-1",
            "claude-code",
            "chat",
            3,
            b"SENTINEL-payload",
            1_760_000_000_000,
        )
        .expect("the metadata record is built");
        let receipt =
            sink.append_request_metadata(&record).expect("the metadata append is accepted");
        assert_eq!(receipt.kind, CaptureWriteKind::MetadataOnly);
        let (everything, records) = sink.read_everything().expect("read back");
        assert_eq!(records, 1);
        assert!(!everything.contains("SENTINEL-payload"));
        assert!(everything.contains(&sha256_hex(b"SENTINEL-payload")));
    }

    /// The record is about **this** body, and contains none of it.
    ///
    /// Both legs, because they fail independently: a record with no digest at
    /// all also contains no payload, and "metadata only" satisfied by metadata
    /// about nothing is the shape §"Data handling" calls not evidence.
    #[test]
    fn the_metadata_record_carries_the_bodys_digest_and_length_and_not_the_body() {
        let class = third_party();
        let body = br#"{"messages":[{"role":"user","content":"SENTINEL-abc"}]}"#;
        let record = RequestMetadataRecord::of(
            &class,
            "req-SENTINEL-abc",
            "agent-SENTINEL-abc",
            "amp",
            0,
            body,
            7,
        )
        .expect("record");

        assert_eq!(record.body_len, body.len() as u64);
        assert_eq!(record.body_sha256_hex, sha256_hex(body));
        assert_eq!(
            record.trust_class,
            SessionTrustClass::THIRD_PARTY_NO_STORE_ID
        );
        assert_eq!(record.wire, "amp");

        let rendered = record.render();
        // The absence, and then the presence that makes it mean something.
        assert!(!rendered.contains("SENTINEL-abc"));
        assert!(rendered.contains(&sha256_hex(body)));
        assert!(rendered.contains(&format!("\"body_len\":{}", body.len())));
        // Every identifier is digested, including the ones a caller steers.
        assert!(rendered.contains(&digested_identifier("req-SENTINEL-abc")));
        assert!(rendered.contains(&digested_identifier("agent-SENTINEL-abc")));
    }

    /// The same body under the trusted-local class produces the same record,
    /// with only the recorded class differing.
    ///
    /// This is what makes `of` safe to call from a first-party path: there is no
    /// branch, so a mis-wired class cannot make the record carry the body.
    #[test]
    fn the_class_changes_the_recorded_id_and_nothing_else() {
        let body = b"SENTINEL-xyz-body";
        let local =
            RequestMetadataRecord::of(&trusted_local(), "req", "agent", "chat", 1, body, 11)
                .expect("record");
        let granted =
            RequestMetadataRecord::of(&third_party(), "req", "agent", "chat", 1, body, 11)
                .expect("record");

        assert_eq!(local.trust_class, SessionTrustClass::TRUSTED_LOCAL_ID);
        assert_eq!(
            granted.trust_class,
            SessionTrustClass::THIRD_PARTY_NO_STORE_ID
        );
        assert_eq!(local.body_sha256_hex, granted.body_sha256_hex);
        assert_eq!(local.body_len, granted.body_len);
        assert!(!local.render().contains("SENTINEL-xyz-body"));
        assert!(!granted.render().contains("SENTINEL-xyz-body"));
    }

    /// A wire id off the allowlist is refused, the refusal does not echo it, and
    /// an id ON the allowlist is accepted — so the refusal is about the
    /// allowlist rather than about a constructor that refuses everything.
    #[test]
    fn a_wire_id_off_the_allowlist_is_refused_without_being_echoed() {
        let class = third_party();
        let refusal = RequestMetadataRecord::of(&class, "req", "agent", "SENTINEL-wire", 0, b"", 0)
            .expect_err("an unlisted wire id must be refused");
        assert_eq!(refusal, CaptureRefusal::DisallowedWireId);
        assert!(!refusal.to_string().contains("SENTINEL-wire"));
        for allowed in ALLOWED_WIRE_IDS {
            let record = RequestMetadataRecord::of(&class, "req", "agent", allowed, 0, b"", 0)
                .expect("an allowlisted wire id is accepted");
            assert_eq!(record.wire, *allowed);
        }
    }

    /// Two appends to one sink are two records, so the count the absence is
    /// measured against grows with what was written.
    #[test]
    fn appends_accumulate_and_the_record_count_tracks_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink = RequestCaptureSink::metadata_only(dir.path().join("deep/requests.jsonl"));
        let class = third_party();
        for index in 0..3u32 {
            let record =
                RequestMetadataRecord::of(&class, "req", "agent", "cursor", index, b"body", 0)
                    .expect("record");
            sink.append_request_metadata(&record).expect("append");
        }
        let (_, records) = sink.read_everything().expect("read back");
        assert_eq!(records, 3);
        // A sink nothing has written to reads back as an honest zero rather
        // than as an error, so a caller cannot mistake "absent" for "clean".
        let empty = RequestCaptureSink::metadata_only(dir.path().join("never-written.jsonl"));
        assert_eq!(
            empty.read_everything().expect("read back"),
            (String::new(), 0)
        );
    }
}
