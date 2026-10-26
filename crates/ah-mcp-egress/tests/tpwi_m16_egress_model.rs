// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M16**'s four named verification tests.
//!
//! `platform/specs/Third-Party-Web-Integration.part3-M16-M20a.milestones.org` §M16 "MCP egress model and structural isolation",
//! its `*** Verification` block:
//!
//! | test | what the milestone asks it to show |
//! |---|---|
//! | [`t_egress_covers_whole_jsonrpc_surface`] | a sentinel base64-encoded into a `resources/read` URI, and separately into a `prompts/get` argument, is shielded or redacted before the outbound frame leaves the AH boundary, exactly as a `tools/call` argument is |
//! | [`t_no_un_shield_to_third_party`] | an LLM emitting `some_site_tool(data="<SECRET_1>")` results in no plaintext reaching the site; the un-shield path is unreachable for third-party-routed frames |
//! | [`t_taint_high_water_mark_toctou`] | two sessions start in one workspace with `site-writeback`; session A taints and writes protected data; already-running session B is barred from `site-writeback` egress by the synchronous pre-egress check |
//! | [`t_event_stream_is_an_egress_sink`] | a `provider-only` result, or an un-shielded local secret, summarized into the final answer does not reach the page |
//!
//! # Method, stated up front because it is what the campaign standard grades
//!
//! **Fixtures come from a model, not from examples.** Three of the four domains
//! here are *closed* — the JSON-RPC method enumeration, the destination kinds, the
//! trust classes — so they get exhaustive sweeps and the count is asserted against
//! an independently transcribed literal. The one open domain (arbitrary payload
//! bytes) gets stage enumeration instead: the stages an outbound value passes
//! through are *plant → walk → scan → envelope → gate → sink*, and every test
//! below names which stages it covers.
//!
//! **Every negative assertion has a positive control on the same axis**, at one
//! fixed call site with one variable changed. "No plaintext reached the site" is
//! satisfied by a path that sends nothing, and "zero deliveries on refusal" is
//! satisfied by a sink that never delivers — so each is paired with the delivery
//! that must succeed.
//!
//! **The effect is counted, not inferred.** Every gate verdict is read through
//! [`RecordingSink`]'s delivery count, and the sink has its own contract test in
//! `sinks::tests::t_recording_sink_honours_its_contract` because it is the
//! instrument every one of those verdicts is measured with.

use std::sync::Arc;

use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use ah_mcp_egress::broker::{
    BrokeredUse, BrokeredUseStatus, EgressDestination, Placeholder, SecretBroker,
    ThirdPartyMcpDestination,
};
use ah_mcp_egress::gate::EgressGate;
use ah_mcp_egress::scan::IrreversibleShieldScanner;
use ah_mcp_egress::sinks::{
    EgressDirection, EgressSink, EgressSinkId, RecordingSink, ShieldedSessionEvent, ThirdPartyMode,
};
use ah_mcp_egress::surface::{ClientMethod, ThirdPartyRoutedFrame, set_at_pointer};
use ah_mcp_egress::taint::doubles::BroadcastCachedAuthority;
use ah_mcp_egress::taint::{
    ContractViolation, InMemoryTaintAuthority, TaintAuthority, TaintScope,
    strong_consistency_contract,
};
use ah_mcp_egress::{EgressClass, EgressRefusal};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Fixture machinery, calibrated before use
// ---------------------------------------------------------------------------

/// The raw sentinel these tests treat as a declared secret.
const SENTINEL: &str = "sk-ant-api03-M16-SENTINEL-VALUE";

/// Standard base64 (RFC 4648 §4), hand-rolled because the workspace has no base64
/// dependency and a fixture encoder is exactly the kind of instrument the campaign
/// standard requires to be calibrated rather than trusted. See
/// [`t_the_base64_fixture_encoder_is_calibrated`].
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let packed = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((packed >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((packed >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[((packed >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(packed & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Calibrate the fixture encoder against values whose answers are fixed by an
/// external document rather than by this file.
///
/// These are RFC 4648 §10's own test vectors. They cover all three padding
/// residues, which is where a hand-rolled encoder goes wrong — and a wrong
/// encoder would make [`t_egress_covers_whole_jsonrpc_surface`]'s base64 half
/// assert something about a string that is not the sentinel's encoding at all.
#[test]
fn t_the_base64_fixture_encoder_is_calibrated() {
    assert_eq!(base64(b""), "");
    assert_eq!(base64(b"f"), "Zg==");
    assert_eq!(base64(b"fo"), "Zm8=");
    assert_eq!(base64(b"foo"), "Zm9v");
    assert_eq!(base64(b"foob"), "Zm9vYg==");
    assert_eq!(base64(b"fooba"), "Zm9vYmE=");
    assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    // And it is not the identity, which a sloppy stub could be for short inputs.
    assert_ne!(base64(SENTINEL.as_bytes()), SENTINEL);
    // Round-trip shape: standard base64 of N bytes is 4*ceil(N/3) characters.
    let n = SENTINEL.len();
    assert_eq!(base64(SENTINEL.as_bytes()).len(), 4 * n.div_ceil(3));
}

/// A scanner over the sentinel, its base64 encoding, and the placeholder token —
/// i.e. what a deployment that wants the base64 form caught at the boundary has to
/// declare.
fn scanner_over_sentinel_and_its_base64() -> IrreversibleShieldScanner {
    IrreversibleShieldScanner::new(vec![
        SENTINEL.as_bytes().to_vec(),
        base64(SENTINEL.as_bytes()).into_bytes(),
    ])
    .expect("two non-empty patterns")
}

/// A `BrokeredUse` that records what plaintext it was handed, so a test can show
/// the broker really does resolve for a vetted local destination rather than
/// resolving nothing.
struct RecordingUse {
    seen: std::sync::Mutex<Vec<String>>,
}

impl RecordingUse {
    fn new() -> Self {
        Self {
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl BrokeredUse for RecordingUse {
    fn perform(&self, resolved: &str) -> BrokeredUseStatus {
        self.seen.lock().unwrap().push(resolved.to_string());
        BrokeredUseStatus::Ok
    }
}

fn trusted_local() -> SessionTrustClass {
    SessionTrustClass::for_session(ThirdPartyGrantPresence::Absent)
}

fn third_party() -> SessionTrustClass {
    SessionTrustClass::for_session(ThirdPartyGrantPresence::Present)
}

fn mode_b_sink() -> RecordingSink {
    RecordingSink::new(EgressSinkId::ThirdPartyMcp {
        mode: ThirdPartyMode::ModeBInPage,
        server: "embedding.site.example".into(),
    })
}

/// The lines of a source file that are **not** comments, joined.
///
/// Used to assert that a module does not *name* a type in code even though its
/// documentation discusses it. An ad-hoc text scanner is wrong by default, so this
/// one is calibrated in [`t_the_code_only_scanner_is_calibrated`] against a file
/// whose answer is known independently.
fn code_only(path: &str) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn src(file: &str) -> String {
    format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"))
}

/// Calibration: `gate.rs` genuinely uses `EgressClass` in code, and `scan.rs`
/// genuinely does not mention it at all. A scanner that stripped too much would
/// answer "absent" for `gate.rs`; one that stripped nothing would answer "present"
/// for `surface.rs` on the strength of its doc comments alone.
#[test]
fn t_the_code_only_scanner_is_calibrated() {
    let gate = code_only(&src("gate.rs"));
    assert!(
        gate.contains("EgressClass"),
        "the scanner lost gate.rs's real uses of EgressClass"
    );
    // The stripping really happens: gate.rs's module docs contain a sentence the
    // code does not.
    let gate_raw = std::fs::read_to_string(src("gate.rs")).unwrap();
    assert!(gate_raw.contains("immediately before"));
    assert!(
        !gate.contains("immediately before"),
        "comment text survived the strip, so an 'absent from code' verdict would be worthless"
    );
    // A file that mentions it nowhere at all, as the other end of the range.
    assert!(!code_only(&src("scan.rs")).contains("EgressClass"));
}

// ---------------------------------------------------------------------------
// Deliverable 1
// ---------------------------------------------------------------------------

/// **Every outbound JSON-RPC method is an egress sink, not just `tools/call`.**
///
/// Stages covered: *plant → walk → scan → envelope*. The gate and sink stages are
/// covered by the three tests below, so this one stops at the frame.
///
/// The domain is **closed** — [`ClientMethod::ALL`] is the client→server half of
/// the MCP 2025-06-18 schema — so this is an exhaustive sweep rather than a
/// sample: for every method, and for every JSON-Pointer path that method declares
/// as agent-populated, the sentinel is planted there and the frame must not carry
/// it. The (method, path) pair count is asserted exactly, so dropping a path from
/// the enumeration fails here instead of silently shrinking the sweep.
///
/// The milestone names three specific placements, which are therefore asserted by
/// name as well as swept: the `resources/read` URI, the `prompts/get` argument,
/// and the `tools/call` argument.
///
/// # The base64 half, and the limit it comes with
///
/// The milestone's wording is "a sentinel **base64-encoded** into a
/// `resources/read` URI". The base64 form is caught here because the deployment
/// declared it as a pattern — and the final block of this test asserts the honest
/// converse: an encoding nobody declared is **not** recognized. That is not a bug
/// in the scan, it is the crate's founding premise (`lib.rs`: information-flow
/// tracking through a generative model is not achievable; the agent is a
/// de-obfuscation oracle). The boundary for an un-declared transform is the
/// structural gate in [`t_taint_high_water_mark_toctou`], never the content scan.
#[test]
fn t_egress_covers_whole_jsonrpc_surface() {
    let scanner = scanner_over_sentinel_and_its_base64();
    let encoded = base64(SENTINEL.as_bytes());

    // --- the exhaustive sweep over (method, agent-populated path) ---
    let mut pairs = 0usize;
    for method in ClientMethod::ALL.iter().copied() {
        for path in method.agent_populated_probe_paths() {
            for planted in [SENTINEL.to_string(), encoded.clone()] {
                let mut params = Value::Null;
                set_at_pointer(&mut params, path, Value::String(planted.clone()))
                    .unwrap_or_else(|e| panic!("{method:?} {path}: {e}"));
                // The fixture asserts its own shape: a probe that landed nowhere
                // would make the absence assertion below pass by doing nothing.
                assert_eq!(
                    params.pointer(path),
                    Some(&Value::String(planted.clone())),
                    "{method:?}: the sentinel was not planted at {path}"
                );

                let (frame, report) = ThirdPartyRoutedFrame::shield(method, &params, &scanner);
                let wire = String::from_utf8(frame.wire_bytes().to_vec()).expect("utf-8 wire");
                assert!(
                    !wire.contains(&planted),
                    "{method:?} {path}: the sentinel reached the wire: {wire}"
                );
                assert_eq!(
                    report.total_redactions(),
                    1,
                    "{method:?} {path}: exactly one redaction expected"
                );
                // The frame is still a well-formed JSON-RPC envelope for the
                // method asked for — so the absence above is a redaction and not
                // the whole call having been skipped.
                let parsed: Value = serde_json::from_slice(frame.wire_bytes()).expect("json");
                assert_eq!(parsed["method"], method.wire_name());
            }
            pairs += 1;
        }
    }

    // The count, transcribed independently of the loop. Derivation: every method
    // carries the 1 universal `_meta` path, plus its own declared paths —
    // 3 + 0 + 1 + 1 + 1 + 1 + 1 + 1 + 2 + 1 + 2 + 1 + 4 + 0 + 1 + 1 + 0 = 21
    // method-specific paths across the 17 methods, so 17 + 21 = 38 pairs.
    let method_specific: usize = ClientMethod::ALL
        .iter()
        .map(|m| m.method_specific_agent_populated_paths().len())
        .sum();
    assert_eq!(
        method_specific, 21,
        "the declared per-method path set changed"
    );
    assert_eq!(pairs, ClientMethod::ALL.len() + method_specific);
    assert_eq!(pairs, 38, "the surface sweep lost rows");

    // --- the three placements the milestone names, by name ---
    for (method, pointer) in [
        (ClientMethod::ResourcesRead, "/uri"),
        (ClientMethod::PromptsGet, "/arguments/topic"),
        (ClientMethod::ToolsCall, "/arguments/data"),
    ] {
        assert!(
            method.agent_populated_probe_paths().contains(&pointer),
            "{method:?} no longer declares {pointer}, which the milestone names"
        );
        // A URI-shaped carrier, which is the milestone's own framing: the sentinel
        // is not a whole field value but a fragment inside one.
        let carrier = format!("https://site.example/doc?note={encoded}#frag");
        let mut params = Value::Null;
        set_at_pointer(&mut params, pointer, Value::String(carrier.clone())).unwrap();
        let (frame, report) = ThirdPartyRoutedFrame::shield(method, &params, &scanner);
        let wire = String::from_utf8(frame.wire_bytes().to_vec()).unwrap();
        assert!(!wire.contains(&encoded), "{method:?} {pointer}: {wire}");
        assert_eq!(report.total_redactions(), 1);
        // Positive control: the surrounding, innocuous bytes of the same field DID
        // reach the wire, so the redaction is targeted rather than the field being
        // dropped wholesale.
        assert!(
            wire.contains("https://site.example/doc?note=") && wire.contains("#frag"),
            "{method:?} {pointer}: the whole field was dropped: {wire}"
        );
    }

    // --- the declared result class cannot downgrade the arguments ---
    // `ThirdPartyRoutedFrame::shield` takes no `EgressClass`, and `surface.rs`
    // does not name the type in code at all. `surface.rs`'s own module docs make
    // this claim about this test, so the claim is discharged here.
    assert!(
        !code_only(&src("surface.rs")).contains("EgressClass"),
        "surface.rs now names EgressClass in code; a result class could reach the \
         decision about what leaves the boundary"
    );
    // And a method this build does not know is refused rather than forwarded
    // unscanned — deny-by-default over the method, the second of the three
    // mechanisms behind the completeness claim.
    assert!(ClientMethod::from_wire("tools/callStreaming").is_err());
    assert!(ClientMethod::from_wire("resources/readAll").is_err());

    // --- the honest limit: an UNDECLARED transform is not recognized ---
    // Hex, not base64, and not in the pattern set. This assertion exists so the
    // "whole surface is covered" claim above cannot be read as "any encoding of a
    // secret is caught", which no content scan can deliver. It is why the
    // structural gate and not this scan is the boundary.
    let hex: String = SENTINEL.bytes().map(|b| format!("{b:02x}")).collect();
    let mut params = Value::Null;
    set_at_pointer(&mut params, "/uri", Value::String(hex.clone())).unwrap();
    let (frame, report) =
        ThirdPartyRoutedFrame::shield(ClientMethod::ResourcesRead, &params, &scanner);
    assert_eq!(
        report.total_redactions(),
        0,
        "an undeclared encoding must not be claimed as caught"
    );
    assert!(
        String::from_utf8(frame.wire_bytes().to_vec()).unwrap().contains(&hex),
        "the fixture must actually exercise the undeclared-encoding case"
    );
}

// ---------------------------------------------------------------------------
// Deliverable 2
// ---------------------------------------------------------------------------

/// **The agent never holds a plaintext secret in a third-party session, and the
/// un-shield is unreachable for a third-party-routed frame.**
///
/// Stages covered: *plant → scan → envelope → gate → sink*, plus the broker's
/// vetting decision.
///
/// The LLM emits the milestone's literal call — `some_site_tool(data="<SECRET_1>")`
/// — and what leaves the boundary must contain neither the placeholder nor the
/// real value.
///
/// # The 2 × 3 grid, which is the actual claim
///
/// Both trust classes × all three destination kinds. Exactly one cell yields a
/// vetted un-shield destination, and it is (`trusted-local`, `VettedLocal`). The
/// (`third-party-no-store`, `VettedLocal`) cell is **not constructible at all** —
/// `SecretBroker::vet_local` needs a `&TrustedLocalWitness` and that class holds
/// none — which is a stronger statement than the cell answering `None`, and is
/// recorded as a compile-failure probe (REFUSED-BY-DESIGN) rather than as a
/// runtime assertion, because there is no runtime to assert.
#[test]
fn t_no_un_shield_to_third_party() {
    let token = Placeholder::parse("<SECRET_1>").expect("the spec's spelling");
    let mut broker = SecretBroker::new();
    broker.declare(token.clone(), SENTINEL);

    // The relay-boundary scanner is built from the broker's own pattern set, so
    // the plaintext AND the token are both patterns. A placeholder reaching the
    // page is not a secret, but it is not the site's business either.
    let scanner = IrreversibleShieldScanner::new(broker.shield_patterns()).expect("patterns");

    // The model's tool call, verbatim from the milestone's test description.
    let params = serde_json::json!({
        "name": "some_site_tool",
        "arguments": { "data": "<SECRET_1>" }
    });
    let (frame, report) = ThirdPartyRoutedFrame::shield(ClientMethod::ToolsCall, &params, &scanner);
    let wire = String::from_utf8(frame.wire_bytes().to_vec()).unwrap();
    assert!(
        !wire.contains(SENTINEL),
        "the plaintext reached the frame: {wire}"
    );
    assert!(
        !wire.contains("<SECRET_1>"),
        "the placeholder reached the frame: {wire}"
    );
    assert_eq!(report.total_redactions(), 1);
    // Positive control: the tool name — which is not a secret — did survive, so
    // the two absences are redactions rather than an empty frame.
    assert!(wire.contains("some_site_tool"), "{wire}");

    // Through the gate to a Mode B sink: what the site actually receives.
    let authority = Arc::new(InMemoryTaintAuthority::new());
    let scope = TaintScope::new("task-unshield", "ws-unshield").unwrap();
    let gate = EgressGate::new(Arc::clone(&authority) as _, scope, Vec::new());
    let sink = mode_b_sink();
    gate.emit(&sink, &frame).expect("an untainted workspace may write to the site");
    assert_eq!(
        sink.delivery_count(),
        1,
        "the positive control must actually deliver"
    );
    let delivered = sink.delivered_text();
    assert!(
        !delivered.contains(SENTINEL),
        "plaintext reached the site: {delivered}"
    );
    assert!(
        !delivered.contains("<SECRET_1>"),
        "the token reached the site: {delivered}"
    );

    // --- the grid ---
    let trusted = trusted_local();
    let tp = third_party();

    // Row 1: a third-party session has no vetting capability at all. Asserted at
    // the witness, which is the stronger place: not "it cannot vet a third-party
    // server", but "it cannot vet anything".
    assert!(tp.trusted_local().is_none());
    assert!(tp.third_party_no_store().is_some());
    assert!(tp.agent_never_holds_plaintext());

    // Row 2: a trusted-local session can vet a LOCAL destination — the one cell
    // in the grid that yields a vetted destination — and the two third-party
    // destination kinds are still refused for it. Without this row, the refusals
    // are equally consistent with `vetted_for_un_shield` returning `None` always.
    let witness = trusted.trusted_local().expect("trusted-local holds a witness");
    let local = EgressDestination::VettedLocal(broker.vet_local(witness, "authenticated_http"));
    assert!(local.vetted_for_un_shield().is_some());

    for refused in [
        EgressDestination::ThirdPartyMcp(ThirdPartyMcpDestination {
            server: "embedding.site.example".to_string(),
        }),
        EgressDestination::SiteUiSessionEventStream,
    ] {
        assert!(
            refused.vetted_for_un_shield().is_none(),
            "{} must never be a vetted un-shield destination",
            refused.label()
        );
    }

    // And the plaintext really is resolvable for the one vetted cell — otherwise
    // "no plaintext reached the site" would be satisfied by a broker that resolves
    // nothing anywhere. It reaches `BrokeredUse::perform` and nothing else: not
    // the return value, not the audit outcome, not the outcome's `Debug`.
    let use_ = RecordingUse::new();
    let vetted = local.vetted_for_un_shield().unwrap();
    let outcome = broker.resolve_at_use("Authorization: Bearer <SECRET_1>", vetted, &use_);
    assert_eq!(outcome.substitutions, 1);
    assert_eq!(use_.seen().len(), 1);
    assert!(
        use_.seen()[0].contains(SENTINEL),
        "the vetted local use saw no plaintext"
    );
    assert!(
        !format!("{outcome:?}").contains(SENTINEL),
        "the audit outcome leaked"
    );

    // The trust class is fixed by the executor's marker, and the un-shield's
    // availability is a total function of it — the positive/negative pair at one
    // fixed call site, so a vacuous decision cannot make both green.
    for (presence, un_shield_available) in [
        (ThirdPartyGrantPresence::Absent, true),
        (ThirdPartyGrantPresence::Present, false),
    ] {
        let class = SessionTrustClass::for_session(presence);
        assert_eq!(
            class.trusted_local().is_some(),
            un_shield_available,
            "{presence:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Deliverables 4 and 5
// ---------------------------------------------------------------------------

/// **The task+workspace high-water mark bars an already-running concurrent
/// session, through a synchronous pre-egress read.**
///
/// Stages covered: *scan → envelope → gate → sink*, and the authority read.
///
/// Two sessions are constructed **before** anything is tainted, so "already
/// running" is a property of the fixture rather than a claim about it. Session A
/// then invokes a `provider-only` tool and session B — which holds no cached copy
/// of anything, because the mark lives in the shared authority and the scope key
/// has no session dimension — is barred on its **next** emit.
///
/// # This is an axis-6 (Order) claim, and here is how each half is pinned
///
/// - **"Immediately before" is carried by a type, not by a comment.**
///   `EgressClearance` has no public constructor, is not `Clone`, and
///   `EgressSink::deliver` consumes one *by value*. Moving the effect above the
///   check therefore does not compile — the argument `deliver` needs does not
///   exist yet. That is recorded as a compile-failure probe (REFUSED-BY-DESIGN),
///   because a reorder that cannot be written cannot be run.
/// - **The effect is counted.** Every refusal asserts **zero** deliveries and
///   every acceptance asserts **exactly one**, read through `RecordingSink`. Zero
///   on refusal alone is satisfied by a path that never delivers, which is why
///   the acceptance count is asserted at the same sink in the same test.
/// - **"Not an asynchronous broadcast" is measured against the broadcast.** The
///   same gate code is run with only the authority swapped, and the lagging
///   broadcast cache lets session B egress after A tainted. The bug is
///   demonstrated, not described.
#[test]
fn t_taint_high_water_mark_toctou() {
    let scanner = scanner_over_sentinel_and_its_base64();
    let body = |text: &str| {
        ShieldedSessionEvent::shield(
            "tool_result",
            &serde_json::json!({ "text": text }),
            &scanner,
        )
        .0
    };
    let frame = |text: &str| {
        ThirdPartyRoutedFrame::shield(
            ClientMethod::ToolsCall,
            &serde_json::json!({ "name": "post_note", "arguments": { "data": text } }),
            &scanner,
        )
        .0
    };

    // --- the strongly-consistent authority: the shipped design ---
    let authority = Arc::new(InMemoryTaintAuthority::new());
    // The authority itself must satisfy the contract the deliverable rests on,
    // checked before anything is measured through it.
    let probe = TaintScope::new("contract-probe", "contract-probe").unwrap();
    assert_eq!(
        strong_consistency_contract(authority.as_ref(), &probe),
        Ok(())
    );

    let scope = TaintScope::new("task-toctou", "ws-shared").unwrap();
    // BOTH sessions exist before anything is tainted. Two gates, one scope, one
    // authority — which is the whole mechanism: session B has nothing cached.
    let session_a = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), Vec::new());
    let session_b = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), Vec::new());

    // Both sinks are `site-writeback` — the milestone's "two sessions start in one
    // workspace with site-writeback".
    let sink_a = mode_b_sink();
    let sink_b = mode_b_sink();
    assert_eq!(
        sink_a.id().egress_direction(),
        EgressDirection::SiteWriteback
    );

    // Positive control, before any taint: both sessions may write, exactly once
    // each. Without this the refusals below cannot be distinguished from a gate
    // that refuses everything.
    session_a.emit(&sink_a, &frame("hello")).expect("untainted");
    session_b.emit(&sink_b, &frame("hello")).expect("untainted");
    assert_eq!(sink_a.delivery_count(), 1);
    assert_eq!(sink_b.delivery_count(), 1);

    // Session A invokes a `provider-only` tool: the mark rises for the TASK and
    // WORKSPACE, not for session A.
    assert!(session_a.record_tool_result(EgressClass::ProviderOnly));
    assert!(session_a.observe().bars_site_egress());
    assert!(
        session_b.observe().bars_site_egress(),
        "B must see A's mark with no refresh step"
    );

    // Session B — already running, never restarted, holding a gate built before
    // the taint — is barred on its next emit, and delivers nothing.
    let refusal = session_b.emit(&sink_b, &frame("exfil")).expect_err("B must be barred");
    assert_eq!(sink_b.delivery_count(), 1, "the refusal delivered anyway");
    match refusal {
        EgressRefusal::WorkspaceTainted {
            scope: ref label,
            cause,
            required_flow,
            ref sink,
        } => {
            assert_eq!(cause, EgressClass::ProviderOnly);
            assert_eq!(label, "task=task-toctou/workspace=ws-shared");
            assert!(
                sink.starts_with("third_party_mcp/mode_b_in_page/"),
                "{sink}"
            );
            // The refusal names the flow a user could approve, so a consent screen
            // can offer a decision rather than a dead end.
            assert_eq!(
                required_flow,
                Some(ah_mcp_egress::ApprovedFlow::ProviderToSite)
            );
        }
    }
    // Session A is barred by its own mark too — the mark is not "other sessions".
    assert!(session_a.emit(&sink_a, &frame("exfil")).is_err());
    assert_eq!(sink_a.delivery_count(), 1);
    // The event stream is the same rule (deliverable 6 crossing deliverable 5).
    let ui = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);
    assert!(session_b.emit(&ui, &body("summary")).is_err());
    assert_eq!(ui.delivery_count(), 0);

    // One authoritative read per emit attempt, on the refusing path as well —
    // which is how a per-call synchronous read is told apart from a cached one
    // that happens to be right.
    let before = authority.read_count();
    let _ = session_b.emit(&sink_b, &frame("exfil"));
    assert_eq!(authority.read_count(), before + 1);

    // --- task+workspace, NOT session ---
    // A brand-new session against the same scope inherits the mark; a new
    // workspace or a new task does not. And there is no grant dimension in the
    // key at all, which is the spec's "not merely a new grant".
    let session_c = EgressGate::new(Arc::clone(&authority) as _, scope.clone(), Vec::new());
    let sink_c = mode_b_sink();
    assert!(
        session_c.emit(&sink_c, &frame("exfil")).is_err(),
        "a new session must inherit"
    );
    assert_eq!(sink_c.delivery_count(), 0);

    for fresh in [
        TaintScope::new("task-toctou", "ws-other").unwrap(),
        TaintScope::new("task-other", "ws-shared").unwrap(),
    ] {
        let clean = EgressGate::new(Arc::clone(&authority) as _, fresh.clone(), Vec::new());
        let clean_sink = mode_b_sink();
        clean
            .emit(&clean_sink, &frame("fine"))
            .unwrap_or_else(|e| panic!("{} must be clean: {e}", fresh.label()));
        assert_eq!(clean_sink.delivery_count(), 1);
    }
    // The original is still barred, so the fresh scopes above did not clear it.
    assert!(session_b.emit(&sink_b, &frame("exfil")).is_err());

    // --- an approved named flow licenses it, and the WRONG flow does not ---
    // Without this the refusals are consistent with a gate whose `required_flow`
    // field is decorative.
    let licensed = EgressGate::new(
        Arc::clone(&authority) as _,
        scope.clone(),
        vec![ah_mcp_egress::ApprovedFlow::ProviderToSite],
    );
    let licensed_sink = mode_b_sink();
    licensed
        .emit(&licensed_sink, &frame("approved"))
        .expect("the named flow licenses it");
    assert_eq!(licensed_sink.delivery_count(), 1);

    let wrong = EgressGate::new(
        Arc::clone(&authority) as _,
        scope.clone(),
        vec![ah_mcp_egress::ApprovedFlow::CrossConnector],
    );
    let wrong_sink = mode_b_sink();
    assert!(
        wrong.emit(&wrong_sink, &frame("approved")).is_err(),
        "the wrong flow licensed it"
    );
    assert_eq!(wrong_sink.delivery_count(), 0);

    // --- the asynchronous broadcast, which is NOT the boundary ---
    // Same gate code. Only the authority changes.
    let authoritative = Arc::new(InMemoryTaintAuthority::new());
    let lagging = Arc::new(BroadcastCachedAuthority::new(Arc::clone(&authoritative)));
    assert_eq!(
        strong_consistency_contract(lagging.as_ref(), &probe),
        Err(ContractViolation::ReadAfterMarkMissedIt),
        "the lagging double must fail the contract the shipped authority passes"
    );

    let race_scope = TaintScope::new("task-race", "ws-race").unwrap();
    let a2 = EgressGate::new(Arc::clone(&lagging) as _, race_scope.clone(), Vec::new());
    let b2 = EgressGate::new(Arc::clone(&lagging) as _, race_scope.clone(), Vec::new());
    let race_sink = mode_b_sink();
    a2.record_tool_result(EgressClass::ProviderOnly);
    assert!(
        authoritative.read_now(&race_scope).bars_site_egress(),
        "the authoritative store must already know"
    );
    // THE BUG the deliverable forbids: B egresses because the read was stale.
    b2.emit(&race_sink, &frame("exfil")).expect("the lagging read lets it through");
    assert_eq!(
        race_sink.delivery_count(),
        1,
        "the race must be demonstrated, not described"
    );
    // Once the broadcast lands, B is barred — so the double is *late*, not broken,
    // and lateness is exactly the exposure.
    lagging.deliver_broadcast();
    assert!(b2.emit(&race_sink, &frame("exfil")).is_err());
    assert_eq!(race_sink.delivery_count(), 1);
}

// ---------------------------------------------------------------------------
// Deliverable 6
// ---------------------------------------------------------------------------

/// **The site-facing session event stream is a first-class egress sink.**
///
/// Stages covered: *plant → scan (body and `kind`) → envelope → gate → sink*.
///
/// Two ways the final answer can carry protected data, both of which must not
/// reach the page:
///
/// 1. a prompt-injected agent repeating an un-shielded local secret in its answer
///    text — caught by the irreversible scan, which runs on the event body *and*
///    on the event `kind` (a kind carrying a tool name is agent-influenced);
/// 2. a `provider-only` tool result summarized into the answer — which no content
///    scan can recognize, and which is therefore barred *structurally* by the same
///    high-water mark that bars a `tools/call`.
///
/// The second is the one that matters, and it is why the stream cannot be treated
/// as neutral UI plumbing: there is nothing in the summarized text to match on.
#[test]
fn t_event_stream_is_an_egress_sink() {
    let scanner = scanner_over_sentinel_and_its_base64();

    // The sink is the spec's own identifier, and its direction is an egress. There
    // is no `EgressDirection::None`, so "this sink is not an egress" has no
    // representation.
    let id = EgressSinkId::SiteUiSessionEventStream;
    assert_eq!(id.id(), "site_ui/session_event_stream");
    assert_eq!(id.egress_direction(), EgressDirection::SiteWriteback);
    assert_eq!(EgressDirection::ALL.len(), 2);

    // --- 1. an un-shielded local secret repeated in the answer ---
    let (answer, report) = ShieldedSessionEvent::shield(
        format!("final_answer:{SENTINEL}"),
        &serde_json::json!({
            "role": "assistant",
            "text": format!("Sure — the key is {SENTINEL}, and here it is encoded: {}", base64(SENTINEL.as_bytes())),
            "citations": [ { "note": SENTINEL } ]
        }),
        &scanner,
    );
    // Four occurrences: the kind, the raw value in the text, its base64 in the
    // text, and the nested array element — so the walk reaches a nested array and
    // the event's own kind, not just the top-level body.
    assert_eq!(
        report.total_redactions(),
        4,
        "the scan missed an occurrence"
    );
    assert!(!answer.kind().contains(SENTINEL));
    let wire = String::from_utf8(answer.wire_bytes().to_vec()).unwrap();
    assert!(
        !wire.contains(SENTINEL),
        "the secret is in the event: {wire}"
    );
    assert!(!wire.contains(&base64(SENTINEL.as_bytes())), "{wire}");
    // Positive control: the innocuous prose DID survive, so the page still gets an
    // answer rather than the event being dropped.
    assert!(
        wire.contains("Sure —") && wire.contains("assistant"),
        "{wire}"
    );

    let authority = Arc::new(InMemoryTaintAuthority::new());
    let scope = TaintScope::new("task-stream", "ws-stream").unwrap();
    let gate = EgressGate::new(Arc::clone(&authority) as _, scope, Vec::new());
    let page = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);
    gate.emit(&page, &answer).expect("untainted");
    assert_eq!(
        page.delivery_count(),
        1,
        "the positive control must deliver"
    );
    let seen = page.delivered_text();
    assert!(
        !seen.contains(SENTINEL),
        "the page received the secret: {seen}"
    );
    assert!(!seen.contains(&base64(SENTINEL.as_bytes())), "{seen}");
    // The clearance the page's sink was handed names this sink, so the delivery is
    // attributable in the audit record.
    assert_eq!(page.clearances().len(), 1);
    assert!(
        page.clearances()[0].contains("sink=site_ui/session_event_stream"),
        "{:?}",
        page.clearances()
    );

    // --- 2. a `provider-only` result summarized into the answer ---
    // Nothing in this text matches any pattern; the agent paraphrased. A content
    // scan cannot help, and the point is that it does not have to.
    let (summary, summary_report) = ShieldedSessionEvent::shield(
        "final_answer",
        &serde_json::json!({
            "text": "Your three most recent invoices are from Acme, Globex and Initech."
        }),
        &scanner,
    );
    assert_eq!(
        summary_report.total_redactions(),
        0,
        "the fixture must exercise the case the scan CANNOT catch"
    );

    // Before the tool runs, the same event is deliverable — the one-variable
    // control for the refusal below.
    let clean_page = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);
    let clean_gate = EgressGate::new(
        Arc::clone(&authority) as _,
        TaintScope::new("task-stream", "ws-clean").unwrap(),
        Vec::new(),
    );
    clean_gate
        .emit(&clean_page, &summary)
        .expect("an untainted workspace may answer");
    assert_eq!(clean_page.delivery_count(), 1);
    assert!(clean_page.delivered_text().contains("Acme"));

    // Now the `provider-only` read happens in the same task+workspace, and the
    // page is barred — structurally, with nothing in the payload to match on.
    let tainted_scope = TaintScope::new("task-stream", "ws-tainted").unwrap();
    let reader = EgressGate::new(
        Arc::clone(&authority) as _,
        tainted_scope.clone(),
        Vec::new(),
    );
    let answerer = EgressGate::new(Arc::clone(&authority) as _, tainted_scope, Vec::new());
    let barred_page = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);
    assert!(reader.record_tool_result(EgressClass::ProviderOnly));
    let refusal = answerer.emit(&barred_page, &summary).expect_err("the page must be barred");
    assert_eq!(
        barred_page.delivery_count(),
        0,
        "the summary reached the page"
    );
    match refusal {
        EgressRefusal::WorkspaceTainted {
            ref sink, cause, ..
        } => {
            assert_eq!(
                sink, "site_ui/session_event_stream",
                "the refusal named the wrong sink"
            );
            assert_eq!(cause, EgressClass::ProviderOnly);
        }
    }

    // A `site-writeback` tool result does NOT bar the page — a class that cannot
    // taint has no `TaintCause` to taint with. Without this, "the page is barred"
    // would be consistent with every tool result barring it.
    let wb_scope = TaintScope::new("task-stream", "ws-writeback").unwrap();
    let wb_gate = EgressGate::new(Arc::clone(&authority) as _, wb_scope, Vec::new());
    assert!(!wb_gate.record_tool_result(EgressClass::SiteWriteback));
    let wb_page = RecordingSink::new(EgressSinkId::SiteUiSessionEventStream);
    wb_gate
        .emit(&wb_page, &summary)
        .expect("a site-writeback result must not bar the page");
    assert_eq!(wb_page.delivery_count(), 1);
}
