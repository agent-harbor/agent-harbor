// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Egress sinks, including the site-facing session event stream.
//!
//! TPWI M16 deliverable 6, from `platform/specs/Third-Party-Web-Integration.md`
//! lines 2262-2277.
//!
//! # Why the event stream is a sink and not plumbing
//!
//! The embed SDK streams `session.on('event', …)` — agent events, intermediate
//! steps, the final answer, AHR excerpts — back into the third-party page. That
//! is `site-writeback` egress. A prompt-injected agent can read a local secret
//! and repeat it in its answer text, and the answer text is a frame on that
//! stream, so treating the stream as neutral UI plumbing leaves a hole the tool
//! -call boundary never sees.
//!
//! So [`EgressSinkId`] has a variant for it, its id is the spec's own
//! `site_ui/session_event_stream`, and it goes through the same
//! [`crate::gate::EgressGate`] and the same irreversible scan as a `tools/call`
//! argument.
//!
//! # There is no "not an egress" direction
//!
//! [`EgressDirection`] has exactly two variants and neither of them is `None`.
//! A sink that is not an egress therefore has no representation, which is the
//! structural form of the spec's "never treating any JSON-RPC method as
//! read-only / not an egress" one layer up from the method enumeration.

use serde_json::Value;

use crate::scan::{IrreversibleShieldScanner, ScanReport};

/// Which third-party integration mode a server is reached through.
///
/// The mode decides the *direction* the spec assigns to the egress: Mode B is
/// `site-writeback` (the page itself is the peer) and Mode A is
/// `cross-connector` (a server-side connector is the peer).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThirdPartyMode {
    /// Mode B: a browser-hosted MCP server inside the third-party page.
    ModeBInPage,
    /// Mode A: a server-side connector.
    ModeAConnector,
}

impl ThirdPartyMode {
    /// Every mode, in canonical order.
    pub const ALL: &'static [Self] = &[Self::ModeBInPage, Self::ModeAConnector];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ModeBInPage => "mode_b_in_page",
            Self::ModeAConnector => "mode_a_connector",
        }
    }
}

/// The direction of an egress.
///
/// Two variants, deliberately. There is no `None`, so "this sink is not an
/// egress" cannot be said.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EgressDirection {
    /// Toward the third-party site (Mode B, and the site-facing event stream).
    SiteWriteback,
    /// Toward another connector (Mode A).
    CrossConnector,
}

impl EgressDirection {
    /// Every direction, in canonical order.
    pub const ALL: &'static [Self] = &[Self::SiteWriteback, Self::CrossConnector];

    /// The stable identifier, in the spec's spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::SiteWriteback => "site-writeback",
            Self::CrossConnector => "cross-connector",
        }
    }
}

/// One egress sink.
///
/// Exhaustive. A new sink must declare its [`EgressDirection`], because
/// [`Self::egress_direction`] has no wildcard arm and there is no direction that
/// means "none".
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EgressSinkId {
    /// A third-party MCP server.
    ThirdPartyMcp {
        /// Which mode it is reached through.
        mode: ThirdPartyMode,
        /// The server identifier, for audit. Never a secret.
        server: String,
    },
    /// The site-facing session event stream — agent events, intermediate steps,
    /// the final answer, AHR excerpts.
    SiteUiSessionEventStream,
}

impl EgressSinkId {
    /// The spec's identifier for the site-facing session event stream.
    pub const SITE_UI_SESSION_EVENT_STREAM: &'static str = "site_ui/session_event_stream";

    /// The sink's audit identifier.
    pub fn id(&self) -> String {
        match self {
            Self::ThirdPartyMcp { mode, server } => {
                format!("third_party_mcp/{}/{server}", mode.id())
            }
            Self::SiteUiSessionEventStream => Self::SITE_UI_SESSION_EVENT_STREAM.to_string(),
        }
    }

    /// The direction of the egress this sink performs.
    ///
    /// Exhaustive `match`, no wildcard. The site-facing event stream is
    /// `site-writeback` — spec line 2265: "that is `site-writeback` egress, not
    /// neutral UI plumbing."
    pub const fn egress_direction(&self) -> EgressDirection {
        match self {
            Self::ThirdPartyMcp {
                mode: ThirdPartyMode::ModeBInPage,
                ..
            } => EgressDirection::SiteWriteback,
            Self::ThirdPartyMcp {
                mode: ThirdPartyMode::ModeAConnector,
                ..
            } => EgressDirection::CrossConnector,
            Self::SiteUiSessionEventStream => EgressDirection::SiteWriteback,
        }
    }
}

mod sealed {
    /// Sealed so that only the two chokepoint types in this crate can be
    /// emitted. Without the seal, a downstream crate could implement
    /// [`super::ShieldedPayload`] on its own type and hand
    /// [`crate::gate::EgressGate::emit`] bytes that never went through the scan
    /// — which would make the gate's guarantee a convention rather than a type.
    pub trait Sealed {}
}

/// A payload that has already been through the irreversible boundary scan.
///
/// **Sealed**: implemented only by [`crate::surface::ThirdPartyRoutedFrame`] and
/// [`ShieldedSessionEvent`], each of which has exactly one constructor and that
/// constructor scans. So `EgressGate::emit` cannot be handed unscanned bytes,
/// by this crate or by any other.
pub trait ShieldedPayload: sealed::Sealed {
    /// The bytes to put on the wire. Post-scan by construction.
    fn wire_bytes(&self) -> &[u8];
    /// A short audit label for what this payload is. Never a secret.
    fn audit_kind(&self) -> String;
}

impl sealed::Sealed for crate::surface::ThirdPartyRoutedFrame {}

impl ShieldedPayload for crate::surface::ThirdPartyRoutedFrame {
    fn wire_bytes(&self) -> &[u8] {
        crate::surface::ThirdPartyRoutedFrame::wire_bytes(self)
    }
    fn audit_kind(&self) -> String {
        format!("jsonrpc/{}", self.method().wire_name())
    }
}

/// One frame of the site-facing session event stream, post-scan.
///
/// The same chokepoint shape as [`crate::surface::ThirdPartyRoutedFrame`]:
/// private fields, no `Default`, one constructor, and that constructor scans.
/// An event whose body was never scanned has no value of this type to live in,
/// so it cannot be emitted.
#[derive(Debug)]
pub struct ShieldedSessionEvent {
    kind: String,
    wire: Vec<u8>,
}

impl ShieldedSessionEvent {
    /// Scan `body` and build the event.
    ///
    /// **The only constructor.** Takes no [`crate::EgressClass`], for the same
    /// reason [`crate::surface::ThirdPartyRoutedFrame::shield`] does not: a tool's
    /// declared result class must not be able to downgrade what the stream
    /// carries.
    pub fn shield(
        kind: impl Into<String>,
        body: &Value,
        scanner: &IrreversibleShieldScanner,
    ) -> (Self, ScanReport) {
        let kind = kind.into();
        let (redacted, mut report) = scanner.redact_json(body);
        // The event's own `kind` is agent-influenced in the general case (a tool
        // name reaches it), so it is scanned too rather than trusted.
        let (scanned_kind, kind_report) = scanner.scan_str(&kind);
        report.absorb(&kind_report);

        let mut envelope = serde_json::Map::new();
        envelope.insert("kind".to_string(), Value::String(scanned_kind.clone()));
        envelope.insert("body".to_string(), redacted);
        let wire = serde_json::to_vec(&Value::Object(envelope))
            .unwrap_or_else(|e| unreachable!("serializing a serde_json::Value cannot fail: {e}"));
        (
            Self {
                kind: scanned_kind,
                wire,
            },
            report,
        )
    }

    /// The event kind, post-scan.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// The bytes to deliver to the page. Post-scan by construction.
    pub fn wire_bytes(&self) -> &[u8] {
        &self.wire
    }
}

impl sealed::Sealed for ShieldedSessionEvent {}

impl ShieldedPayload for ShieldedSessionEvent {
    fn wire_bytes(&self) -> &[u8] {
        &self.wire
    }
    fn audit_kind(&self) -> String {
        format!("session_event/{}", self.kind)
    }
}

/// Something that can receive a cleared payload.
///
/// [`Self::deliver`] takes a [`crate::gate::EgressClearance`] **by value**. The
/// clearance has no public constructor and is minted only inside
/// [`crate::gate::EgressGate::emit`], *after* the synchronous pre-egress taint
/// read. So "the check happens immediately before the effect" is not a property
/// of the control flow that a refactor could reorder: the effect's argument does
/// not exist until the check has run.
pub trait EgressSink {
    /// Which sink this is.
    fn id(&self) -> EgressSinkId;
    /// Perform the delivery, consuming the clearance.
    fn deliver(&self, clearance: crate::gate::EgressClearance, bytes: &[u8]);
}

/// A sink that counts and records what it delivered.
///
/// Only compiled with the `test-doubles` feature. It is an *instrument*, so it
/// carries assertions of its own in [`mod@tests`]: a recording sink that
/// under-reports would make every "zero deliveries on refusal" verdict in this
/// crate agree with the instrument rather than with the code, which is the
/// double the campaign standard singles out.
#[cfg(any(test, feature = "test-doubles"))]
#[derive(Debug)]
pub struct RecordingSink {
    id: EgressSinkId,
    delivered: std::sync::Mutex<Vec<Vec<u8>>>,
    clearances: std::sync::Mutex<Vec<String>>,
}

#[cfg(any(test, feature = "test-doubles"))]
impl RecordingSink {
    /// A recording sink standing in for `id`.
    pub fn new(id: EgressSinkId) -> Self {
        Self {
            id,
            delivered: std::sync::Mutex::new(Vec::new()),
            clearances: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// How many payloads actually reached the far end.
    pub fn delivery_count(&self) -> usize {
        self.delivered.lock().unwrap().len()
    }

    /// Every delivered payload, in order.
    pub fn delivered(&self) -> Vec<Vec<u8>> {
        self.delivered.lock().unwrap().clone()
    }

    /// The concatenation of everything delivered, as lossy text — for asserting
    /// that a sentinel did or did not reach the far end.
    pub fn delivered_text(&self) -> String {
        self.delivered
            .lock()
            .unwrap()
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The audit summary of each clearance the sink was handed.
    pub fn clearances(&self) -> Vec<String> {
        self.clearances.lock().unwrap().clone()
    }
}

#[cfg(any(test, feature = "test-doubles"))]
impl EgressSink for RecordingSink {
    fn id(&self) -> EgressSinkId {
        self.id.clone()
    }
    fn deliver(&self, clearance: crate::gate::EgressClearance, bytes: &[u8]) {
        self.clearances.lock().unwrap().push(clearance.audit_summary());
        self.delivered.lock().unwrap().push(bytes.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanner() -> IrreversibleShieldScanner {
        IrreversibleShieldScanner::new(vec![b"sk-ant-SENTINEL".to_vec()]).unwrap()
    }

    /// The spec's own sink identifier, transcribed from the spec text rather than
    /// from the constant it is being compared against.
    #[test]
    fn t_site_ui_sink_id_is_the_spec_spelling() {
        assert_eq!(
            EgressSinkId::SiteUiSessionEventStream.id(),
            "site_ui/session_event_stream"
        );
        assert_eq!(
            EgressSinkId::SITE_UI_SESSION_EVENT_STREAM,
            "site_ui/session_event_stream"
        );
    }

    /// Every sink has a direction, and the direction enum has no "not an
    /// egress" member. Asserted per sink rather than as a count.
    #[test]
    fn t_every_sink_is_an_egress_with_the_specs_direction() {
        assert_eq!(EgressDirection::ALL.len(), 2);
        assert_eq!(
            EgressSinkId::ThirdPartyMcp {
                mode: ThirdPartyMode::ModeBInPage,
                server: "page".into()
            }
            .egress_direction(),
            EgressDirection::SiteWriteback,
            "spec line 2187-2188: Mode B is a site-writeback egress"
        );
        assert_eq!(
            EgressSinkId::ThirdPartyMcp {
                mode: ThirdPartyMode::ModeAConnector,
                server: "conn".into()
            }
            .egress_direction(),
            EgressDirection::CrossConnector,
            "spec line 2187-2188: Mode A is a cross-connector egress"
        );
        assert_eq!(
            EgressSinkId::SiteUiSessionEventStream.egress_direction(),
            EgressDirection::SiteWriteback,
            "spec line 2265: the event stream IS site-writeback egress"
        );
        assert_eq!(EgressDirection::SiteWriteback.id(), "site-writeback");
        assert_eq!(EgressDirection::CrossConnector.id(), "cross-connector");
        for mode in ThirdPartyMode::ALL {
            assert!(!mode.id().is_empty());
        }
    }

    /// A session event's body AND its kind are both scanned. A kind carrying a
    /// tool name is agent-influenced, so trusting it would leave a channel open.
    #[test]
    fn t_session_event_scans_body_and_kind() {
        let sc = scanner();
        let (event, report) = ShieldedSessionEvent::shield(
            "answer:sk-ant-SENTINEL",
            &serde_json::json!({ "text": "the key is sk-ant-SENTINEL" }),
            &sc,
        );
        assert_eq!(
            report.total_redactions(),
            2,
            "one in the kind, one in the body"
        );
        assert!(!event.kind().contains("sk-ant-SENTINEL"));
        let wire = String::from_utf8(event.wire_bytes().to_vec()).unwrap();
        assert!(
            !wire.contains("sk-ant-SENTINEL"),
            "sentinel reached the page: {wire}"
        );
        assert_eq!(
            event.audit_kind(),
            format!("session_event/answer:{}", crate::scan::REDACTION_MARKER_STR)
        );
    }

    /// The recording sink's own contract, because it is the instrument every
    /// delivery-count verdict is read through.
    #[test]
    fn t_recording_sink_honours_its_contract() {
        use crate::gate::EgressGate;
        use crate::taint::{InMemoryTaintAuthority, TaintScope};
        use std::sync::Arc;

        let authority = Arc::new(InMemoryTaintAuthority::new());
        let scope = TaintScope::new("task", "ws").unwrap();
        let gate = EgressGate::new(Arc::clone(&authority) as _, scope, Vec::new());
        let sink = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);

        // It starts empty, so a later "zero deliveries" assertion is not a
        // property of the sink's initial state being unobservable.
        assert_eq!(sink.delivery_count(), 0);
        assert!(sink.delivered().is_empty());
        assert_eq!(sink.delivered_text(), "");
        assert!(sink.clearances().is_empty());

        // It counts EXACTLY ONE per accepted delivery, and records the bytes it
        // was handed rather than some summary of them.
        let sc = scanner();
        let (a, _) = ShieldedSessionEvent::shield("k1", &serde_json::json!({"t": "aaa"}), &sc);
        gate.emit(&sink, &a).expect("untainted workspace");
        assert_eq!(sink.delivery_count(), 1);
        assert_eq!(sink.delivered()[0], a.wire_bytes().to_vec());
        assert!(sink.delivered_text().contains("aaa"));
        assert_eq!(sink.clearances().len(), 1);

        let (b, _) = ShieldedSessionEvent::shield("k2", &serde_json::json!({"t": "bbb"}), &sc);
        gate.emit(&sink, &b).expect("untainted workspace");
        assert_eq!(
            sink.delivery_count(),
            2,
            "the sink must not collapse two deliveries into one"
        );
        assert_eq!(sink.delivered()[1], b.wire_bytes().to_vec());
        assert!(sink.delivered_text().contains("aaa") && sink.delivered_text().contains("bbb"));

        // And it reports its own id faithfully.
        assert_eq!(sink.id(), EgressSinkId::SiteUiSessionEventStream);
    }
}
