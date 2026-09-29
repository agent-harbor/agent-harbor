// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The whole outbound JSON-RPC surface, every method of which is an egress sink.
//!
//! TPWI M16 deliverable 1, from `platform/specs/Third-Party-Web-Integration.md`
//! lines 2168-2200.
//!
//! # The claim and the three things that make it true
//!
//! The claim is *"every outbound JSON-RPC request to a third-party MCP server is
//! an egress sink — not just `tools/call` arguments"*. Three separate mechanisms
//! carry it, because a completeness claim over a protocol surface cannot rest on
//! an enumeration alone:
//!
//! 1. **Deny by default over the payload.** [`ThirdPartyRoutedFrame::shield`]
//!    walks *every* string in the `params` value — object **keys** as well as
//!    values, at every depth, inside arrays — rather than a per-method list of
//!    interesting fields. A field nobody enumerated is covered because nothing
//!    is skipped. This is the same move M15 made when it inverted the SSRF
//!    deny-list's polarity: a list of the things whoever wrote it thought of is
//!    not a boundary.
//!
//! 2. **Deny by default over the method.** [`ClientMethod::from_wire`] returns
//!    [`UnknownMethod`] rather than an `Option` that a caller can `unwrap_or`
//!    into a pass, and there is no `Other(String)` variant. A method MCP adds
//!    after this file was written is **refused**, not forwarded unscanned.
//!
//! 3. **No representation for the downgrade.** [`ThirdPartyRoutedFrame::shield`]
//!    takes no [`crate::EgressClass`]. A tool's declared *result* class cannot
//!    downgrade the risk of its *arguments* because the function that decides
//!    what leaves the boundary never receives the class. This module does not
//!    name the type at all; `t_egress_covers_whole_jsonrpc_surface` asserts that
//!    from this file's own source text.
//!
//! And the frame type is the chokepoint: [`ThirdPartyRoutedFrame`] has private
//! fields, no `Default`, and exactly one constructor — the one that scans. There
//! is no way to obtain wire bytes that have not been through the scan.
//!
//! # Provenance of the method list
//!
//! The 17 variants are the `ClientRequest` and `ClientNotification` unions of
//! the **Model Context Protocol schema, revision 2025-06-18** — the
//! client→server direction, which is the only direction whose payloads AH
//! populates. Server→client methods (`sampling/createMessage`, `roots/list`,
//! `elicitation/create`, `notifications/message`, …) are deliberately absent:
//! they are *inbound*, and an inbound frame is not an egress sink.
//!
//! The count is load-bearing and it is grounded outside this file two ways: the
//! spec's own per-method list (lines 2170-2183) names `tools/call`,
//! `resources/read`, `resources/subscribe`, `resources/unsubscribe`,
//! `prompts/get` and `completion/complete` explicitly, and every one of those
//! six is asserted present by name in this module's `mod tests`; and the schema's two unions
//! contribute 13 requests and 4 notifications, asserted separately so a variant
//! filed under the wrong kind fails.

use serde_json::Value;

use crate::scan::{IrreversibleShieldScanner, ScanReport};

/// Whether a method is a JSON-RPC **request** (it has an `id` and expects a
/// response) or a **notification** (no `id`, no response).
///
/// Both carry agent-populated bytes out of the AH boundary, so both are egress
/// sinks; the distinction exists only so the enumeration can be checked against
/// the schema's two separate unions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageKind {
    /// A JSON-RPC request: has an `id`, expects a response.
    Request,
    /// A JSON-RPC notification: no `id`, no response.
    Notification,
}

/// One client→server MCP method.
///
/// Exhaustive and closed: there is **no** `Other(String)` variant, so an
/// unrecognized method has no representation and cannot be routed. Every `match`
/// in this crate over this type is wildcard-free, which is what makes "a new
/// method fails to compile rather than silently passing" true rather than
/// aspirational.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ClientMethod {
    // ---- ClientRequest union (13) ----
    /// `initialize`
    Initialize,
    /// `ping`
    Ping,
    /// `resources/list`
    ResourcesList,
    /// `resources/templates/list`
    ResourcesTemplatesList,
    /// `resources/read`
    ResourcesRead,
    /// `resources/subscribe`
    ResourcesSubscribe,
    /// `resources/unsubscribe`
    ResourcesUnsubscribe,
    /// `prompts/list`
    PromptsList,
    /// `prompts/get`
    PromptsGet,
    /// `tools/list`
    ToolsList,
    /// `tools/call`
    ToolsCall,
    /// `logging/setLevel`
    LoggingSetLevel,
    /// `completion/complete`
    CompletionComplete,
    // ---- ClientNotification union (4) ----
    /// `notifications/initialized`
    NotificationsInitialized,
    /// `notifications/cancelled`
    NotificationsCancelled,
    /// `notifications/progress`
    NotificationsProgress,
    /// `notifications/roots/list_changed`
    NotificationsRootsListChanged,
}

/// JSON-Pointer paths inside `params` that **every** MCP request and
/// notification can carry, whatever its method.
///
/// MCP's base `Request`/`Notification` types give every message a free-form
/// `params._meta` object. That is why there is no such thing as an MCP method
/// whose outbound payload is structurally empty, and therefore no method that
/// can be treated as "read-only / not an egress" — including `ping`.
pub const UNIVERSAL_AGENT_POPULATED_PATHS: &[&str] = &["/_meta/ah.egress.probe"];

impl ClientMethod {
    /// Every client→server method, in canonical order (requests then
    /// notifications, each in schema order).
    pub const ALL: &'static [Self] = &[
        Self::Initialize,
        Self::Ping,
        Self::ResourcesList,
        Self::ResourcesTemplatesList,
        Self::ResourcesRead,
        Self::ResourcesSubscribe,
        Self::ResourcesUnsubscribe,
        Self::PromptsList,
        Self::PromptsGet,
        Self::ToolsList,
        Self::ToolsCall,
        Self::LoggingSetLevel,
        Self::CompletionComplete,
        Self::NotificationsInitialized,
        Self::NotificationsCancelled,
        Self::NotificationsProgress,
        Self::NotificationsRootsListChanged,
    ];

    /// The JSON-RPC `method` string.
    ///
    /// Exhaustive `match`, no wildcard.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Ping => "ping",
            Self::ResourcesList => "resources/list",
            Self::ResourcesTemplatesList => "resources/templates/list",
            Self::ResourcesRead => "resources/read",
            Self::ResourcesSubscribe => "resources/subscribe",
            Self::ResourcesUnsubscribe => "resources/unsubscribe",
            Self::PromptsList => "prompts/list",
            Self::PromptsGet => "prompts/get",
            Self::ToolsList => "tools/list",
            Self::ToolsCall => "tools/call",
            Self::LoggingSetLevel => "logging/setLevel",
            Self::CompletionComplete => "completion/complete",
            Self::NotificationsInitialized => "notifications/initialized",
            Self::NotificationsCancelled => "notifications/cancelled",
            Self::NotificationsProgress => "notifications/progress",
            Self::NotificationsRootsListChanged => "notifications/roots/list_changed",
        }
    }

    /// This method's index in [`Self::ALL`], derived from the enum.
    ///
    /// Exhaustive `match`, no wildcard. A new variant fails to compile here, and
    /// `t_method_enumeration_is_exhaustive` compares the ordinals to `ALL`'s
    /// indices, so a variant added to the enum but not to `ALL` fails the suite.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::Initialize => 0,
            Self::Ping => 1,
            Self::ResourcesList => 2,
            Self::ResourcesTemplatesList => 3,
            Self::ResourcesRead => 4,
            Self::ResourcesSubscribe => 5,
            Self::ResourcesUnsubscribe => 6,
            Self::PromptsList => 7,
            Self::PromptsGet => 8,
            Self::ToolsList => 9,
            Self::ToolsCall => 10,
            Self::LoggingSetLevel => 11,
            Self::CompletionComplete => 12,
            Self::NotificationsInitialized => 13,
            Self::NotificationsCancelled => 14,
            Self::NotificationsProgress => 15,
            Self::NotificationsRootsListChanged => 16,
        }
    }

    /// Request or notification.
    ///
    /// Exhaustive `match`, no wildcard: a new variant must declare its kind.
    pub const fn kind(self) -> MessageKind {
        match self {
            Self::Initialize
            | Self::Ping
            | Self::ResourcesList
            | Self::ResourcesTemplatesList
            | Self::ResourcesRead
            | Self::ResourcesSubscribe
            | Self::ResourcesUnsubscribe
            | Self::PromptsList
            | Self::PromptsGet
            | Self::ToolsList
            | Self::ToolsCall
            | Self::LoggingSetLevel
            | Self::CompletionComplete => MessageKind::Request,
            Self::NotificationsInitialized
            | Self::NotificationsCancelled
            | Self::NotificationsProgress
            | Self::NotificationsRootsListChanged => MessageKind::Notification,
        }
    }

    /// The method the wire string names.
    ///
    /// **Fail-closed by return type.** An unrecognized method is an error, not
    /// an `Option` a caller can turn into a pass and not an `Other(String)`
    /// variant that would route unscanned bytes to a third party. A method MCP
    /// adds tomorrow is refused today.
    pub fn from_wire(method: &str) -> Result<Self, UnknownMethod> {
        Self::ALL
            .iter()
            .copied()
            .find(|candidate| candidate.wire_name() == method)
            .ok_or_else(|| UnknownMethod {
                method: method.to_string(),
            })
    }

    /// JSON-Pointer paths inside `params` that this method in particular lets
    /// the agent populate, **on top of**
    /// [`UNIVERSAL_AGENT_POPULATED_PATHS`].
    ///
    /// Exhaustive `match`, no wildcard: a new method cannot be added without
    /// declaring its agent-populated fields, and
    /// `t_egress_covers_whole_jsonrpc_surface` drives its sentinel fixtures off
    /// this list — so a method that reaches the enum without reaching this
    /// function fails to compile, and one that declares an empty list is still
    /// probed through the universal path.
    ///
    /// This list is **not** consulted by the scan. It exists so the *tests* can
    /// enumerate the surface; the scan itself walks everything (see
    /// [`ThirdPartyRoutedFrame::shield`]). A field missing from this list is a
    /// gap in the fixtures, never a gap in the boundary.
    pub const fn method_specific_agent_populated_paths(self) -> &'static [&'static str] {
        match self {
            // The client's own identity and capability advertisement. Not
            // model-generated, but AH-populated and outbound all the same.
            Self::Initialize => &[
                "/clientInfo/name",
                "/clientInfo/version",
                "/capabilities/experimental/ah",
            ],
            // `ping` has no method-specific params at all. Declared empty rather
            // than absent, and still covered by the universal `_meta` path.
            Self::Ping => &[],
            Self::ResourcesList => &["/cursor"],
            Self::ResourcesTemplatesList => &["/cursor"],
            // Spec lines 2172-2178: the URI is a first-class exfil channel.
            Self::ResourcesRead => &["/uri"],
            Self::ResourcesSubscribe => &["/uri"],
            Self::ResourcesUnsubscribe => &["/uri"],
            Self::PromptsList => &["/cursor"],
            // Spec lines 2179-2181: the prompt NAME as well as its arguments.
            Self::PromptsGet => &["/name", "/arguments/topic"],
            Self::ToolsList => &["/cursor"],
            Self::ToolsCall => &["/name", "/arguments/data"],
            Self::LoggingSetLevel => &["/level"],
            // Spec line 2182: "and any other request whose params the agent
            // populates — all argument/reference fields."
            Self::CompletionComplete => {
                &["/ref/name", "/ref/uri", "/argument/name", "/argument/value"]
            }
            Self::NotificationsInitialized => &[],
            Self::NotificationsCancelled => &["/reason"],
            Self::NotificationsProgress => &["/message"],
            Self::NotificationsRootsListChanged => &[],
        }
    }

    /// Every agent-populated probe path for this method: the universal ones
    /// followed by the method-specific ones.
    ///
    /// Never empty, for any method — which is the executable form of "no
    /// JSON-RPC method may be treated as read-only / not an egress".
    pub fn agent_populated_probe_paths(self) -> Vec<&'static str> {
        UNIVERSAL_AGENT_POPULATED_PATHS
            .iter()
            .copied()
            .chain(self.method_specific_agent_populated_paths().iter().copied())
            .collect()
    }
}

/// A JSON-RPC method this build does not know.
///
/// Its only role is to be **refused**: see
/// [`ClientMethod::from_wire`]. Carrying the offending spelling lets the audit
/// record say which method was attempted without any code path being able to
/// route it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownMethod {
    /// The unrecognized `method` string.
    pub method: String,
}

impl std::fmt::Display for UnknownMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "refusing to route JSON-RPC method {:?} to a third party: not in this build's \
             client→server enumeration, and an un-enumerated method is refused rather than \
             forwarded",
            self.method
        )
    }
}

impl std::error::Error for UnknownMethod {}

/// An outbound JSON-RPC frame that has been through the irreversible shielding
/// scan and is cleared to leave the AH boundary toward a third party.
///
/// # The chokepoint
///
/// Private fields, no `Default`, no public constructor other than
/// [`Self::shield`], and the wire bytes are reachable only from an instance. So
/// "every outbound frame is scanned" is not a discipline the call sites follow —
/// unscanned wire bytes have no value of this type to live in.
///
/// Deliberately not `Clone`: a frame is one delivery. It is also not
/// `serde::Serialize`, because a derived serializer would be a second route to
/// the bytes that bypasses [`Self::wire_bytes`]'s documentation.
#[derive(Debug)]
pub struct ThirdPartyRoutedFrame {
    method: ClientMethod,
    /// The scanned, redacted JSON text. Never the pre-scan bytes.
    wire: Vec<u8>,
}

impl ThirdPartyRoutedFrame {
    /// Scan `params` and build the outbound frame.
    ///
    /// **The only constructor.** Every string in `params` is scanned — values
    /// and object keys alike, at every depth, inside arrays — with no regard for
    /// the method and no regard for any tool's declared result
    /// [`crate::EgressClass`], which this function does not take and this module
    /// does not name.
    ///
    /// Returns the frame and the scan's report. The report carries counts and
    /// pattern ids only; it never carries a matched value.
    pub fn shield(
        method: ClientMethod,
        params: &Value,
        scanner: &IrreversibleShieldScanner,
    ) -> (Self, ScanReport) {
        // NOT `params.clone()` first. `Value`'s `Clone` recurses, so cloning a
        // hostile 200 000-deep params value overflows the stack *before* the
        // depth bound is ever consulted — the axis-4 shape where a guard is
        // correct and unreachable. `redact_json` reads the input by reference
        // and stops descending at `MAX_JSON_DEPTH`, so no traversal in this
        // function is deeper than the bound.
        let (redacted, report) = scanner.redact_json(params);

        let envelope = build_envelope(method, redacted);
        // `serde_json::to_vec` on a `Value` cannot fail: a `Value` has no
        // non-string map keys and no non-finite floats to reject.
        let wire = serde_json::to_vec(&envelope)
            .unwrap_or_else(|e| unreachable!("serializing a serde_json::Value cannot fail: {e}"));
        (Self { method, wire }, report)
    }

    /// The method this frame invokes.
    pub const fn method(&self) -> ClientMethod {
        self.method
    }

    /// The bytes to put on the wire. Post-scan by construction.
    pub fn wire_bytes(&self) -> &[u8] {
        &self.wire
    }
}

/// Build the JSON-RPC envelope for a scanned params value.
///
/// A notification carries no `id`; a request carries one. The `id` is a
/// placeholder here because this crate models the egress boundary rather than
/// the transport's correlation state.
fn build_envelope(method: ClientMethod, params: Value) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
    map.insert(
        "method".to_string(),
        Value::String(method.wire_name().to_string()),
    );
    match method.kind() {
        MessageKind::Request => {
            map.insert("id".to_string(), Value::from(1u64));
        }
        MessageKind::Notification => {}
    }
    map.insert("params".to_string(), params);
    Value::Object(map)
}

/// Write `leaf` at `pointer` inside `root`, creating intermediate objects.
///
/// A test helper in shape but `pub` on purpose: the verification test lives in
/// `tests/`, and a helper the test re-implements is a second transcription of
/// the pointer grammar. Only object steps are supported, which is all
/// [`ClientMethod::method_specific_agent_populated_paths`] uses; an unsupported
/// pointer is an error rather than a silent no-op, because a silently-skipped
/// probe path is a fixture that passes by doing nothing.
pub fn set_at_pointer(root: &mut Value, pointer: &str, leaf: Value) -> Result<(), PointerError> {
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(PointerError {
            pointer: pointer.to_string(),
            reason: "a JSON pointer must start with '/'",
        });
    };
    let steps: Vec<String> = rest
        .split('/')
        // RFC 6901 escapes, in the order the RFC requires (`~1` before `~0`).
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect();
    if steps.iter().any(String::is_empty) {
        return Err(PointerError {
            pointer: pointer.to_string(),
            reason: "an empty pointer step is not supported by this helper",
        });
    }
    if !root.is_object() {
        *root = Value::Object(serde_json::Map::new());
    }
    let mut cursor = root;
    for step in &steps[..steps.len() - 1] {
        let map = cursor.as_object_mut().ok_or(PointerError {
            pointer: pointer.to_string(),
            reason: "an intermediate step resolved to a non-object",
        })?;
        cursor = map.entry(step.clone()).or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !cursor.is_object() {
            *cursor = Value::Object(serde_json::Map::new());
        }
    }
    let last = steps.last().expect("steps is non-empty");
    cursor
        .as_object_mut()
        .ok_or(PointerError {
            pointer: pointer.to_string(),
            reason: "the final step's parent is not an object",
        })?
        .insert(last.clone(), leaf);
    Ok(())
}

/// A pointer [`set_at_pointer`] cannot honour.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PointerError {
    /// The offending pointer.
    pub pointer: String,
    /// Why it was refused.
    pub reason: &'static str,
}

impl std::fmt::Display for PointerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot set JSON pointer {:?}: {}",
            self.pointer, self.reason
        )
    }
}

impl std::error::Error for PointerError {}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the tests need the depth bound: production code in this module never
    // names it, because `redact_json` owns the walk and therefore owns the bound.
    use crate::scan::{IrreversibleShieldScanner, MAX_JSON_DEPTH, SERDE_JSON_PARSE_DEPTH_LIMIT};

    fn scanner() -> IrreversibleShieldScanner {
        IrreversibleShieldScanner::new(vec![b"sk-ant-123456".to_vec()]).expect("valid scanner")
    }

    /// `ALL`, the enum and the wire names agree, and the two schema unions have
    /// the cardinalities the schema gives them.
    ///
    /// The independently-known values this calibrates against: the spec's own
    /// per-method list names six methods explicitly, and MCP revision
    /// 2025-06-18's `ClientRequest` union has 13 members while
    /// `ClientNotification` has 4. Three quantities, and 13 + 4 = 17 = ALL.len()
    /// ties them together so none can drift alone.
    #[test]
    fn t_method_enumeration_is_exhaustive() {
        assert_eq!(ClientMethod::ALL.len(), 17);
        for (index, method) in ClientMethod::ALL.iter().copied().enumerate() {
            assert_eq!(
                method.ordinal(),
                index,
                "{method:?} sits at the wrong index of ALL"
            );
            assert_eq!(ClientMethod::from_wire(method.wire_name()), Ok(method));
        }
        // Every ordinal appears exactly once, so `ALL` has no duplicate and no
        // hole — a set comparison, not a length check.
        let ordinals: std::collections::BTreeSet<usize> =
            ClientMethod::ALL.iter().map(|m| m.ordinal()).collect();
        assert_eq!(ordinals.len(), ClientMethod::ALL.len());
        assert_eq!(
            *ordinals.iter().next_back().unwrap(),
            ClientMethod::ALL.len() - 1
        );
        // Wire names are unique.
        let names: std::collections::BTreeSet<&str> =
            ClientMethod::ALL.iter().map(|m| m.wire_name()).collect();
        assert_eq!(
            names.len(),
            ClientMethod::ALL.len(),
            "two methods share a wire name"
        );

        let requests =
            ClientMethod::ALL.iter().filter(|m| m.kind() == MessageKind::Request).count();
        let notifications = ClientMethod::ALL
            .iter()
            .filter(|m| m.kind() == MessageKind::Notification)
            .count();
        assert_eq!(requests, 13, "MCP 2025-06-18 ClientRequest has 13 members");
        assert_eq!(
            notifications, 4,
            "MCP 2025-06-18 ClientNotification has 4 members"
        );
        assert_eq!(requests + notifications, ClientMethod::ALL.len());

        // The six methods the spec names explicitly must all be present.
        for named_by_spec in [
            "tools/call",
            "resources/read",
            "resources/subscribe",
            "resources/unsubscribe",
            "prompts/get",
            "completion/complete",
        ] {
            assert!(
                ClientMethod::from_wire(named_by_spec).is_ok(),
                "spec lines 2170-2183 name {named_by_spec} and this build does not know it"
            );
        }
    }

    /// An un-enumerated method is refused, not forwarded — and the refusal is
    /// exact, so a near-miss spelling cannot slip through a loosened compare.
    #[test]
    fn t_unknown_method_is_refused_not_forwarded() {
        // Positive control on the same axis: the exact names DO parse.
        assert!(ClientMethod::from_wire("tools/call").is_ok());
        assert!(ClientMethod::from_wire("resources/templates/list").is_ok());

        // 1. extension, with and without a path-separator boundary.
        for extended in [
            "tools/call/extra",
            "tools/callx",
            "resources/read2",
            "ping ",
        ] {
            assert_eq!(
                ClientMethod::from_wire(extended).unwrap_err().method,
                extended,
                "{extended} must be refused"
            );
        }
        // 2. prefix.
        for prefix in ["tools/", "tools", "resources/templates", "pin", ""] {
            assert!(
                ClientMethod::from_wire(prefix).is_err(),
                "{prefix:?} must be refused"
            );
        }
        // 3. case variant — MCP method names are case-sensitive and nothing
        //    normalizes them, so these must be refused.
        for cased in [
            "Tools/Call",
            "TOOLS/CALL",
            "logging/setlevel",
            "logging/SETLEVEL",
        ] {
            assert!(
                ClientMethod::from_wire(cased).is_err(),
                "{cased} must be refused"
            );
        }
        // 4. a plausible future method, which is the case this rule exists for.
        assert!(ClientMethod::from_wire("tools/callStreaming").is_err());
        assert!(ClientMethod::from_wire("elicitation/create").is_err());
    }

    /// No method has an empty probe set. This is "no JSON-RPC method may be
    /// treated as read-only" in executable form: `ping`,
    /// `notifications/initialized` and `notifications/roots/list_changed`
    /// declare no method-specific fields and are still covered, because MCP's
    /// base type gives every message a `params._meta`.
    #[test]
    fn t_every_method_has_at_least_one_agent_populated_path() {
        assert!(!UNIVERSAL_AGENT_POPULATED_PATHS.is_empty());
        for method in ClientMethod::ALL.iter().copied() {
            let paths = method.agent_populated_probe_paths();
            assert!(!paths.is_empty(), "{method:?} has no probe path");
            for p in &paths {
                assert!(
                    p.starts_with('/'),
                    "{method:?} probe path {p} is not a JSON pointer"
                );
            }
            // The universal paths must be present for every method, not merely
            // available: a method-specific list cannot shadow them.
            for universal in UNIVERSAL_AGENT_POPULATED_PATHS {
                assert!(
                    paths.contains(universal),
                    "{method:?} lost the universal probe path"
                );
            }
        }
        // The three declared-empty methods, named so that silently giving one a
        // field (or removing a field from another) is visible here.
        let empty: Vec<&str> = ClientMethod::ALL
            .iter()
            .copied()
            .filter(|m| m.method_specific_agent_populated_paths().is_empty())
            .map(|m| m.wire_name())
            .collect();
        assert_eq!(
            empty,
            vec![
                "ping",
                "notifications/initialized",
                "notifications/roots/list_changed"
            ]
        );
    }

    /// The scan reaches object KEYS, not just values. A value-only walk
    /// forwards `{"<secret>": 1}` verbatim.
    #[test]
    fn t_scan_reaches_object_keys() {
        let params = serde_json::json!({ "sk-ant-123456": 1 });
        let (frame, report) =
            ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &params, &scanner());
        assert_eq!(report.total_redactions(), 1);
        let wire = String::from_utf8(frame.wire_bytes().to_vec()).unwrap();
        assert!(
            !wire.contains("sk-ant-123456"),
            "the key reached the wire: {wire}"
        );
    }

    /// Two keys that redact to the same marker must both survive as distinct
    /// keys. Without the disambiguation one sibling is silently dropped, which
    /// is data loss the count would not show.
    #[test]
    fn t_colliding_redacted_keys_do_not_drop_a_sibling() {
        // Two DIFFERENT patterns, because that is the only way two distinct keys
        // can redact to the same marker: one pattern gives `[M]` and `x[M]`, which
        // do not collide at all.
        //
        // Census row SC15 caught this: the first version of this fixture used
        // `sk-ant-123456` and `x-sk-ant-123456` against a single pattern, so
        // `obj.len() == 2` held whether or not the disambiguation loop existed and
        // deleting it was invisible. The test's NAME asserted a property its
        // fixture never created.
        let two =
            IrreversibleShieldScanner::new(vec![b"secret-alpha".to_vec(), b"secret-beta".to_vec()])
                .expect("two valid patterns");

        // The fixture asserts its own shape: both keys must redact to the SAME
        // text, or this test is back to covering nothing. Let the assertion be the
        // comment — a note claiming "these collide" can go stale, this cannot.
        let (key_a, _) = two.scan_str("secret-alpha");
        let (key_b, _) = two.scan_str("secret-beta");
        assert_eq!(
            key_a, key_b,
            "the fixture must actually produce a collision"
        );
        assert_eq!(key_a, crate::scan::REDACTION_MARKER_STR);

        let mut params = serde_json::Map::new();
        params.insert("secret-alpha".to_string(), Value::from(1u64));
        params.insert("secret-beta".to_string(), Value::from(2u64));
        let (frame, report) =
            ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &Value::Object(params), &two);
        assert_eq!(report.total_redactions(), 2);
        let parsed: Value = serde_json::from_slice(frame.wire_bytes()).unwrap();
        let obj = parsed["params"].as_object().unwrap();
        assert_eq!(obj.len(), 2, "a sibling key was dropped: {obj:?}");
        let values: std::collections::BTreeSet<u64> =
            obj.values().map(|v| v.as_u64().unwrap()).collect();
        assert_eq!(
            values,
            [1, 2].into_iter().collect(),
            "a sibling's VALUE was lost"
        );
        // Exactly one key carries the disambiguating suffix, so the collision was
        // resolved rather than avoided.
        let suffixed = obj.keys().filter(|k| k.contains('#')).count();
        assert_eq!(suffixed, 1, "expected one disambiguated key: {obj:?}");

        // And the original single-pattern shape still behaves: two keys that do
        // NOT collide keep their own spellings, so the disambiguation does not fire
        // where it is not needed.
        let mut distinct = serde_json::Map::new();
        distinct.insert("sk-ant-123456".to_string(), Value::from(1u64));
        distinct.insert("x-sk-ant-123456".to_string(), Value::from(2u64));
        let (frame, _) = ThirdPartyRoutedFrame::shield(
            ClientMethod::ToolsCall,
            &Value::Object(distinct),
            &scanner(),
        );
        let parsed: Value = serde_json::from_slice(frame.wire_bytes()).unwrap();
        let obj = parsed["params"].as_object().unwrap();
        assert_eq!(obj.len(), 2);
        assert_eq!(obj.keys().filter(|k| k.contains('#')).count(), 0);
    }

    /// Nesting deeper than the bound is refused wholesale rather than walked,
    /// and the cut is recorded. Fixtures sit exactly AT the bound and exactly
    /// one past it, built by construction from the constant.
    #[test]
    fn t_params_depth_is_bounded_at_and_past_the_bound() {
        // ---- the CONSTANT itself, pinned independently of the fixtures ----
        //
        // Census row SC17: both fixtures below are derived from MAX_JSON_DEPTH,
        // which is the right way to build them (a literal someone computed once is
        // what lets a comment lie about a fixture) — but it means moving the
        // constant moves the fixtures with it, so `64 -> 65` was invisible. The
        // fix is not to un-derive the fixtures; it is to pin the constant.
        //
        // The number, transcribed independently of the fixtures below.
        assert_eq!(MAX_JSON_DEPTH, 64, "the walk bound changed");
        // The PROPERTY that makes the number correct — `MAX_JSON_DEPTH` strictly
        // below serde_json's own nesting limit — is asserted at COMPILE time in
        // `scan.rs` rather than here. Clippy pointed out (correctly) that a
        // comparison between two constants has a constant value, and the right
        // answer to that is not to silence it but to move the check where a
        // constant comparison belongs: a `const _: () = assert!(…)` is a build
        // failure rather than a test failure, which outranks any test.

        // And the premise that argument rests on is PROVED here rather than cited:
        // `serde_json`'s parser really does refuse at 128 levels, so a params value
        // that arrived as bytes cannot approach the walk bound. An unasserted
        // unreachability premise is a guess.
        let deep_text = |levels: usize| {
            let mut s = String::new();
            for _ in 0..levels {
                s.push_str("{\"a\":");
            }
            s.push_str("\"x\"");
            for _ in 0..levels {
                s.push('}');
            }
            s
        };
        assert!(
            serde_json::from_str::<Value>(&deep_text(SERDE_JSON_PARSE_DEPTH_LIMIT - 1)).is_ok(),
            "127 levels must parse, or this probe is measuring the wrong bound"
        );
        assert!(
            serde_json::from_str::<Value>(&deep_text(SERDE_JSON_PARSE_DEPTH_LIMIT + 1)).is_err(),
            "serde_json must refuse 129 levels; MAX_JSON_DEPTH's unreachability \
             argument depends on it"
        );

        // Exactly at the bound: the innermost string sits at depth
        // MAX_JSON_DEPTH - 1 and IS scanned.
        let at_bound = nested(MAX_JSON_DEPTH - 1, "sk-ant-123456", false);
        let (frame, report) =
            ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &at_bound, &scanner());
        assert_eq!(
            report.depth_cuts(),
            0,
            "a value at the bound must be walked, not cut"
        );
        assert_eq!(
            report.total_redactions(),
            1,
            "a value at the bound must be scanned"
        );
        assert!(!String::from_utf8_lossy(frame.wire_bytes()).contains("sk-ant-123456"));

        // Exactly one past: the walk stops and the subtree is replaced.
        let past_bound = nested(MAX_JSON_DEPTH, "sk-ant-123456", false);
        let (frame, report) =
            ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &past_bound, &scanner());
        assert_eq!(report.depth_cuts(), 1, "a value past the bound must be cut");
        let wire = String::from_utf8_lossy(frame.wire_bytes()).to_string();
        assert!(
            !wire.contains("sk-ant-123456"),
            "bytes below the cut reached the wire: {wire}"
        );
    }

    /// A hostile params value far deeper than the bound must refuse rather than
    /// abort the process. Driven through the public constructor, which is where
    /// the exposure is, and with an array level interleaved so the array arm is
    /// bounded too rather than only the object arm.
    ///
    /// The depth is `MAX_JSON_DEPTH * 8` rather than something enormous, and the
    /// reason is a finding in its own right: **`serde_json::Value`'s `Drop` is
    /// recursive**, so a deep enough `Value` aborts the process while being torn
    /// down, whatever the code under test does. A first draft of this fixture used
    /// 4 000 levels and the test died with `SIGABRT` — in the *fixture*, not in
    /// `shield`.
    ///
    /// That is a limit on the probe rather than on the boundary, and the reason it
    /// is not a production exposure is recorded on
    /// [`crate::scan::MAX_JSON_DEPTH`]: a params value that arrived over the wire
    /// was built by `serde_json::from_slice`, whose own 128-level nesting limit
    /// refuses the frame long before either bound is approached. A caller that
    /// builds a `Value` programmatically owns that hazard, and it is a hazard of
    /// holding the value at all, not of handing it to this crate.
    #[test]
    fn t_deeply_nested_params_do_not_abort() {
        for interleave_arrays in [false, true] {
            let hostile = nested(MAX_JSON_DEPTH * 8, "sk-ant-123456", interleave_arrays);
            let (frame, report) =
                ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &hostile, &scanner());
            assert_eq!(
                report.depth_cuts(),
                1,
                "interleave_arrays={interleave_arrays}"
            );
            let wire = String::from_utf8_lossy(frame.wire_bytes()).to_string();
            assert!(!wire.contains("sk-ant-123456"));
            // Control: the refusal is a *cut*, and the frame is still
            // well-formed JSON — proving the walk ran and returned rather than
            // the whole call being skipped.
            let parsed: Value = serde_json::from_slice(frame.wire_bytes()).unwrap();
            assert_eq!(parsed["method"], "tools/call");
        }
    }

    /// Build `{"a":{"a":{…"a":"<leaf>"}}}` with `depth` levels, so the string
    /// sits at recursion depth `depth`. With `interleave_arrays`, every other
    /// level is a one-element array instead of an object, so the array arm of
    /// the walk is exercised at depth as well.
    ///
    /// Iterative, because a recursive builder would overflow before the code
    /// under test got a chance to.
    fn nested(depth: usize, leaf: &str, interleave_arrays: bool) -> Value {
        let mut value = Value::String(leaf.to_string());
        for level in 0..depth {
            if interleave_arrays && level % 2 == 0 {
                value = Value::Array(vec![value]);
            } else {
                let mut map = serde_json::Map::new();
                map.insert("a".to_string(), value);
                value = Value::Object(map);
            }
        }
        value
    }

    /// `set_at_pointer` must actually write where it says, and must refuse
    /// rather than silently no-op — a fixture whose probe path was skipped
    /// passes by doing nothing.
    #[test]
    fn t_set_at_pointer_writes_or_refuses() {
        let mut root = Value::Null;
        set_at_pointer(&mut root, "/a/b/c", Value::String("x".into())).unwrap();
        assert_eq!(root["a"]["b"]["c"], Value::String("x".into()));
        // Pointer to a path whose parent is currently a string: the helper
        // replaces the string with an object rather than failing, so a probe
        // never lands nowhere.
        set_at_pointer(&mut root, "/a/b/c/d", Value::String("y".into())).unwrap();
        assert_eq!(root["a"]["b"]["c"]["d"], Value::String("y".into()));
        // Refusals.
        assert!(set_at_pointer(&mut root, "no-leading-slash", Value::Null).is_err());
        assert!(set_at_pointer(&mut root, "/a//b", Value::Null).is_err());
        // RFC 6901 escapes.
        let mut escaped = Value::Null;
        set_at_pointer(&mut escaped, "/a~1b", Value::from(1u64)).unwrap();
        assert_eq!(escaped["a/b"], Value::from(1u64));
        let mut tilde = Value::Null;
        set_at_pointer(&mut tilde, "/a~0b", Value::from(1u64)).unwrap();
        assert_eq!(tilde["a~b"], Value::from(1u64));
    }

    /// The envelope carries an `id` for a request and omits it for a
    /// notification — the one place `MessageKind` changes behaviour, so the
    /// distinction is asserted rather than merely declared.
    #[test]
    fn t_envelope_id_presence_follows_message_kind() {
        // The expectation is transcribed INDEPENDENTLY from the MCP 2025-06-18
        // schema's `ClientNotification` union, not read back from `kind()`.
        //
        // Census row SF08: the first version matched on `method.kind()` and then
        // asserted the envelope agreed with it — so reclassifying
        // `logging/setLevel` as a notification moved the expectation along with the
        // code and the row survived. A constant the test loops over itself.
        const NOTIFICATIONS_PER_SCHEMA: &[&str] = &[
            "notifications/initialized",
            "notifications/cancelled",
            "notifications/progress",
            "notifications/roots/list_changed",
        ];
        assert_eq!(NOTIFICATIONS_PER_SCHEMA.len(), 4);

        for method in ClientMethod::ALL.iter().copied() {
            let is_notification = NOTIFICATIONS_PER_SCHEMA.contains(&method.wire_name());
            // `kind()` must agree with the schema, asserted against the literal
            // list rather than used as the oracle.
            assert_eq!(
                method.kind() == MessageKind::Notification,
                is_notification,
                "{method:?} disagrees with the schema's ClientNotification union"
            );

            let (frame, _) =
                ThirdPartyRoutedFrame::shield(method, &serde_json::json!({}), &scanner());
            let parsed: Value = serde_json::from_slice(frame.wire_bytes()).unwrap();
            assert_eq!(parsed["method"], method.wire_name());
            if is_notification {
                assert!(
                    parsed.get("id").is_none(),
                    "{method:?} must not carry an id"
                );
            } else {
                assert!(parsed.get("id").is_some(), "{method:?} lost its id");
            }
        }
    }
}
