// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CACP-M1 verification of the capture normalizer and scrubber
//! (`specs/Cloud-Session-Event-Capture.md` § Canonical `SessionEvent`
//! Mapping, § Security & Privacy; CACP-AREQ1, CACP-AREQ4;
//! `milestones/2026-12-17-Cloud-Session-Event-Capture.milestones.org`,
//! CACP-M1).
//!
//! Every `CapturedPayload` variant is normalized and each resulting
//! `SessionEvent` is checked three ways:
//!
//! 1. its variant is the one the spec's mapping table names;
//! 2. its SSZ union selector is the index that variant had before cloud
//!    capture existed (a constant table below, independent of the code under
//!    test), and the event decodes back unchanged from SSZ and JSON;
//! 3. its SSZ bytes equal the golden bytes in
//!    `tests/golden/cacp_normalizer_ssz.json`, recorded from the union as it
//!    stood before CACP-M1 (bless with `AH_CACP_BLESS_GOLDEN=1`).
//!
//! # Mocks
//!
//! None: the captured events are invented fixtures, the normalizer and the
//! contract types are the real ones.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::PathBuf;

use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::capture::normalize::{CLOUD_TOOL_APPROVAL_CATEGORY, observation};
use ah_cloud_sessions::capture::{
    CaptureTransportTier, CapturedCloudEvent, CapturedPayload, CapturedPlanEntry,
    CapturedPullRequestState, CloudActivityStatus, CloudEventNormalizer, DegradeCause,
    RateLimitPhase, scrub_event,
};
use ah_rest_api_contract::SessionEvent;
use ssz::{Decode, Encode};

/// The SSZ union index of every canonical variant the normalizer may emit,
/// as `ah_rest_api_contract::SessionEvent` declared them before cloud
/// capture (CACP-AREQ4: none may move). Written out by hand from the union's
/// declaration order, so a reordered union fails here even if the golden
/// file were re-blessed.
const PRE_CACP_SELECTORS: &[(&str, u8)] = &[
    ("Status", 0),
    ("Log", 1),
    ("Error", 2),
    ("Thought", 3),
    ("ToolUse", 4),
    ("ToolResult", 5),
    ("FileEdit", 6),
    ("FileRead", 7),
    ("Diff", 8),
    ("UserInput", 9),
    ("Plan", 10),
    ("TurnComplete", 11),
    ("SessionAwaitingInput", 21),
    ("LoginRequired", 32),
    ("SessionWaitingForRateLimitReset", 34),
    ("SessionRateLimitWaitCompleted", 35),
    ("SessionActivityObservation", 43),
    ("SessionGitCommitAttributed", 44),
    ("SessionPullRequestAttributed", 45),
    ("ApprovalRequired", 53),
];

/// The variant name of a canonical event (only those the normalizer emits;
/// anything else is a test failure by itself).
fn variant_name(event: &SessionEvent) -> &'static str {
    match event {
        SessionEvent::Status(_) => "Status",
        SessionEvent::Log(_) => "Log",
        SessionEvent::Error(_) => "Error",
        SessionEvent::Thought(_) => "Thought",
        SessionEvent::ToolUse(_) => "ToolUse",
        SessionEvent::ToolResult(_) => "ToolResult",
        SessionEvent::FileEdit(_) => "FileEdit",
        SessionEvent::FileRead(_) => "FileRead",
        SessionEvent::Diff(_) => "Diff",
        SessionEvent::UserInput(_) => "UserInput",
        SessionEvent::Plan(_) => "Plan",
        SessionEvent::TurnComplete(_) => "TurnComplete",
        SessionEvent::SessionAwaitingInput(_) => "SessionAwaitingInput",
        SessionEvent::LoginRequired(_) => "LoginRequired",
        SessionEvent::SessionWaitingForRateLimitReset(_) => "SessionWaitingForRateLimitReset",
        SessionEvent::SessionRateLimitWaitCompleted(_) => "SessionRateLimitWaitCompleted",
        SessionEvent::SessionActivityObservation(_) => "SessionActivityObservation",
        SessionEvent::SessionGitCommitAttributed(_) => "SessionGitCommitAttributed",
        SessionEvent::SessionPullRequestAttributed(_) => "SessionPullRequestAttributed",
        SessionEvent::ApprovalRequired(_) => "ApprovalRequired",
        other => panic!("the normalizer emitted an unexpected variant: {other:?}"),
    }
}

/// Fails to compile when a payload variant is added without a sample here.
fn exhaustive(payload: &CapturedPayload) {
    match payload {
        CapturedPayload::AssistantDelta { .. }
        | CapturedPayload::AssistantMessage { .. }
        | CapturedPayload::Thought { .. }
        | CapturedPayload::ToolStart { .. }
        | CapturedPayload::ToolResult { .. }
        | CapturedPayload::FileRead { .. }
        | CapturedPayload::FileEdit { .. }
        | CapturedPayload::Diff { .. }
        | CapturedPayload::Plan { .. }
        | CapturedPayload::ApprovalRequested { .. }
        | CapturedPayload::ApprovalResolved { .. }
        | CapturedPayload::StatusChanged { .. }
        | CapturedPayload::RateLimit { .. }
        | CapturedPayload::CommitAttributed { .. }
        | CapturedPayload::PullRequestAttributed { .. }
        | CapturedPayload::TurnComplete { .. }
        | CapturedPayload::UserInput { .. }
        | CapturedPayload::Error { .. }
        | CapturedPayload::FidelityDegraded { .. }
        | CapturedPayload::FidelityRestored { .. }
        | CapturedPayload::Unrecognized { .. } => {}
    }
}

/// The number of `CapturedPayload` variants (see [`exhaustive`]).
const PAYLOAD_VARIANTS: usize = 21;

/// One sample of every payload variant, with `text` in every free-text
/// field, and the canonical variants the spec's mapping table names for it.
fn samples(text: &str) -> Vec<(CapturedPayload, Vec<&'static str>)> {
    let t = |label: &str| format!("{label} {text}");
    vec![
        (
            CapturedPayload::AssistantDelta { text: t("delta") },
            vec!["Log"],
        ),
        (
            CapturedPayload::AssistantMessage { text: t("message") },
            vec!["Log"],
        ),
        (
            CapturedPayload::Thought { text: t("thought") },
            vec!["Thought"],
        ),
        (
            CapturedPayload::ToolStart {
                tool_call_id: t("call-1"),
                name: t("Bash"),
                args_json: serde_json::json!({"command": t("ls")}).to_string(),
            },
            vec!["ToolUse"],
        ),
        (
            CapturedPayload::ToolResult {
                tool_call_id: t("call-1"),
                name: t("Bash"),
                output: t("output"),
                success: true,
                exit_code: Some(0),
            },
            vec!["ToolResult"],
        ),
        (
            CapturedPayload::FileRead {
                path: t("src/lib.rs"),
                start_line: Some(1),
                end_line: Some(20),
            },
            vec!["FileRead"],
        ),
        (
            CapturedPayload::FileEdit {
                path: t("src/lib.rs"),
                lines_added: 3,
                lines_removed: 1,
                description: Some(t("edit")),
            },
            vec!["FileEdit"],
        ),
        (
            CapturedPayload::Diff {
                path: t("src/lib.rs"),
                tool_call_id: Some(t("call-2")),
                old_text: Some(t("old")),
                new_text: Some(t("new")),
            },
            vec!["Diff"],
        ),
        (
            CapturedPayload::Plan {
                entries: vec![CapturedPlanEntry {
                    content: t("step"),
                    status: "in_progress".into(),
                    priority: "high".into(),
                }],
                is_update: false,
            },
            vec!["Plan"],
        ),
        (
            CapturedPayload::ApprovalRequested {
                request_id: t("approval-1"),
                tool_name: t("Bash"),
                summary: t("run the tests"),
            },
            vec!["ApprovalRequired", "SessionAwaitingInput"],
        ),
        (
            CapturedPayload::ApprovalResolved {
                request_id: t("approval-1"),
                approved: true,
            },
            vec!["SessionActivityObservation"],
        ),
        (
            CapturedPayload::StatusChanged {
                status: CloudActivityStatus::Running,
            },
            vec!["Status", "SessionActivityObservation"],
        ),
        (
            CapturedPayload::RateLimit {
                phase: RateLimitPhase::Waiting {
                    reset_at_ms: 1_766_000_360_000,
                    limit_window: Some("5h".into()),
                },
                account: t("account"),
            },
            vec!["SessionWaitingForRateLimitReset"],
        ),
        (
            CapturedPayload::RateLimit {
                phase: RateLimitPhase::Completed,
                account: t("account"),
            },
            vec!["SessionRateLimitWaitCompleted"],
        ),
        (
            CapturedPayload::CommitAttributed {
                commit_sha: "0123456789abcdef0123456789abcdef01234567".into(),
                parent_shas: vec!["89abcdef0123456789abcdef0123456789abcdef".into()],
                authored_at: "2026-12-18T00:00:00Z".into(),
                lines_added: 10,
                lines_removed: 2,
                repo_fingerprint: t("fp"),
            },
            vec!["SessionGitCommitAttributed"],
        ),
        (
            CapturedPayload::PullRequestAttributed {
                pr_number: 42,
                head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
                state: CapturedPullRequestState::Opened,
                repo_fingerprint: t("fp"),
            },
            vec!["SessionPullRequestAttributed"],
        ),
        (
            CapturedPayload::TurnComplete {
                stop_reason: t("end_turn"),
                input_tokens: 100,
                output_tokens: 50,
            },
            vec!["TurnComplete"],
        ),
        (
            CapturedPayload::UserInput {
                text: t("please"),
                author: Some(t("ada")),
            },
            vec!["UserInput"],
        ),
        (CapturedPayload::Error { message: t("boom") }, vec!["Error"]),
        (
            CapturedPayload::FidelityDegraded {
                from: CaptureTransportTier::BrowserCdp,
                to: Some(CaptureTransportTier::CoarsePoll),
                cause: DegradeCause::AuthExpired,
                detail: t("401"),
            },
            vec!["SessionActivityObservation", "LoginRequired"],
        ),
        (
            CapturedPayload::FidelityRestored {
                from: CaptureTransportTier::CoarsePoll,
                to: CaptureTransportTier::BrowserCdp,
            },
            vec!["SessionActivityObservation"],
        ),
        (
            CapturedPayload::Unrecognized {
                provider_kind: t("mystery_card"),
            },
            vec!["SessionActivityObservation"],
        ),
    ]
}

fn captured(index: usize, payload: CapturedPayload) -> CapturedCloudEvent {
    CapturedCloudEvent {
        service: ServiceId::Cursor,
        external_session_id: "bc-cacp-golden".into(),
        provider_event_id: format!("evt-{index}"),
        seq: index as u64 + 1,
        timestamp_ms: 1_766_000_000_000 + index as u64,
        transport_tier: CaptureTransportTier::NativeApi,
        payload,
    }
}

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/cacp_normalizer_ssz.json")
}

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cacp-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}.log"));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            #[allow(clippy::disallowed_methods)] // The failure log prints its path.
            {
                eprintln!("test log: {} ({size} bytes)", self.path.display());
            }
        }
    }
}

/// CACP-M1 `cacp_normalizer_preserves_ssz_union_and_maps_all_variants`.
///
/// Vacuity guard: at least 12 distinct canonical variants are produced, and
/// every one is checked against the pre-CACP selector table and the golden
/// bytes. Negative control: an unrecognized item becomes a degraded
/// observation only, never a `ToolUse`, and an unknown payload kind is
/// refused at decoding. Falsifying mutation: change any arm of
/// `CloudEventNormalizer::normalize` (map `Thought` to `Log`, drop the
/// `SessionAwaitingInput` of an approval) and the variant-coverage or golden
/// assertion fails.
#[test]
fn cacp_normalizer_preserves_ssz_union_and_maps_all_variants() {
    let mut log = TestLog::new("cacp_normalizer_preserves_ssz_union_and_maps_all_variants");
    let selectors: BTreeMap<&str, u8> = PRE_CACP_SELECTORS.iter().copied().collect();
    let normalizer = CloudEventNormalizer::new("ah-session-golden");
    let samples = samples("");
    assert_eq!(
        samples.len(),
        PAYLOAD_VARIANTS + 1,
        "one sample per variant (two for RateLimit)"
    );
    let kinds: BTreeSet<&str> = samples.iter().map(|(p, _)| p.kind()).collect();
    assert_eq!(
        kinds.len(),
        PAYLOAD_VARIANTS,
        "every payload kind sampled: {kinds:?}"
    );

    let mut produced: BTreeMap<String, String> = BTreeMap::new();
    let mut distinct: BTreeSet<&'static str> = BTreeSet::new();
    for (index, (payload, expected)) in samples.into_iter().enumerate() {
        exhaustive(&payload);
        let kind = payload.kind();
        let event = captured(index, payload);
        let events = normalizer.normalize(&event);
        let names: Vec<&str> = events.iter().map(variant_name).collect();
        log.line(format!("{index} {kind} -> {names:?}"));
        assert_eq!(names, expected, "mapping of {kind}");

        for (position, canonical) in events.iter().enumerate() {
            let name = variant_name(canonical);
            distinct.insert(name);
            let bytes = canonical.as_ssz_bytes();
            let selector = *selectors
                .get(name)
                .unwrap_or_else(|| panic!("{name} has no pre-CACP selector on record"));
            assert_eq!(
                bytes.first().copied(),
                Some(selector),
                "{name} moved in the SSZ union"
            );
            let decoded = SessionEvent::from_ssz_bytes(&bytes)
                .unwrap_or_else(|e| panic!("{name} does not decode from SSZ: {e:?}"));
            assert_eq!(&decoded, canonical, "{name} SSZ round trip");
            let json = serde_json::to_string(canonical).expect("json");
            let from_json: SessionEvent = serde_json::from_str(&json).expect("json decode");
            assert_eq!(&from_json, canonical, "{name} JSON round trip");
            produced.insert(
                format!("{index:02}-{kind}-{position}-{name}"),
                hex_of(&bytes),
            );
        }
    }
    log.line(format!("distinct canonical variants: {distinct:?}"));
    assert!(
        distinct.len() >= 12,
        "vacuity: only {} distinct canonical variants",
        distinct.len()
    );

    // The golden bytes.
    let path = golden_path();
    if std::env::var_os("AH_CACP_BLESS_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("golden dir");
        let mut text = serde_json::to_string_pretty(&produced).expect("golden json");
        text.push('\n');
        std::fs::write(&path, text).expect("bless golden");
    }
    let golden: BTreeMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} (bless with AH_CACP_BLESS_GOLDEN=1)",
                path.display()
            )
        }))
        .expect("golden parses");
    assert_eq!(
        golden.keys().collect::<Vec<_>>(),
        produced.keys().collect::<Vec<_>>(),
        "the golden fixture names the same events"
    );
    for (key, bytes) in &produced {
        assert_eq!(
            &golden[key], bytes,
            "SSZ bytes of {key} differ from the golden"
        );
    }

    // Negative control: what cannot be classified is reported, not guessed.
    let unknown = captured(
        99,
        CapturedPayload::Unrecognized {
            provider_kind: "tool_call_maybe".into(),
        },
    );
    let events = normalizer.normalize(&unknown);
    assert!(
        events.iter().all(|e| !matches!(
            e,
            SessionEvent::ToolUse(_) | SessionEvent::ToolResult(_) | SessionEvent::FileEdit(_)
        )),
        "an unrecognized item became a tool event: {events:?}"
    );
    let SessionEvent::SessionActivityObservation(observed) = &events[0] else {
        panic!("not an observation: {events:?}");
    };
    assert_eq!(observed.name, observation::UNRECOGNIZED.as_bytes());
    let payload: serde_json::Value = serde_json::from_slice(&observed.payload).expect("payload");
    assert_eq!(payload["degraded"], true);
    assert_eq!(payload["transportTier"], "native_api");
    let refused = serde_json::from_value::<CapturedPayload>(serde_json::json!({
        "kind": "tool_use_guess", "name": "Bash"
    }));
    assert!(refused.is_err(), "an unknown payload kind was accepted");

    // The approval names the cloud category; auth loss names the provider.
    let approval = normalizer.normalize(&captured(
        7,
        CapturedPayload::ApprovalRequested {
            request_id: "r1".into(),
            tool_name: "Bash".into(),
            summary: String::new(),
        },
    ));
    let SessionEvent::ApprovalRequired(required) = &approval[0] else {
        panic!("{approval:?}")
    };
    assert_eq!(required.category, CLOUD_TOOL_APPROVAL_CATEGORY.as_bytes());
    assert_eq!(required.summary, b"approve Bash");
}

/// The credential filter over every payload variant (CACP-M1 deliverable 4):
/// a header, a cookie, a CDP endpoint and provider keys written into every
/// free-text field of every variant reach neither the normalized events'
/// JSON nor their SSZ bytes. Falsifying mutation: make `scrub_event` return
/// `Ok(0)` without touching the payload and the leak assertion fails.
#[test]
fn cacp_scrubber_strips_credentials_from_every_captured_payload() {
    let mut log = TestLog::new("cacp_scrubber_strips_credentials_from_every_captured_payload");
    let ghp = format!(
        "ghp_{}",
        "A1b2C3d4".repeat(5).chars().take(36).collect::<String>()
    );
    let secret_text = format!(
        "see ws://127.0.0.1:9222/devtools/browser/0b1c-77 key sk-ant-api03-{} {ghp} \
         Authorization: Bearer opaqueTOKEN0123456789 then Cookie: sessionKey=COOKIEVALUE42; theme=dark",
        "Z".repeat(24)
    );
    let markers = [
        "9222/devtools",
        "sk-ant-api03",
        "ghp_",
        "opaqueTOKEN0123456789",
        "COOKIEVALUE42",
    ];
    let normalizer = CloudEventNormalizer::new("ah-session-scrub");
    let mut scrubbed_fields = 0;
    for (index, (payload, _)) in samples(&secret_text).into_iter().enumerate() {
        let kind = payload.kind();
        let mut event = captured(index, payload);
        event.provider_event_id = format!("evt-{index}-Bearer opaqueTOKEN0123456789");
        let raw = serde_json::to_string(&event).expect("json");
        let had_secret = markers.iter().any(|m| raw.contains(m));
        scrubbed_fields += scrub_event(&mut event).expect("scrubs");
        let events = normalizer.normalize(&event);
        for canonical in &events {
            let json = serde_json::to_string(canonical).expect("json");
            let bytes = canonical.as_ssz_bytes();
            for marker in markers {
                assert!(
                    !json.contains(marker),
                    "{kind}: {marker} leaked into {json}"
                );
                assert!(
                    !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                    "{kind}: {marker} leaked into the SSZ bytes"
                );
            }
        }
        log.line(format!(
            "{kind}: had secret {had_secret}, {} events clean",
            events.len()
        ));
    }
    // Vacuity: the secrets were really there to remove.
    assert!(
        scrubbed_fields >= PAYLOAD_VARIANTS,
        "only {scrubbed_fields} values scrubbed"
    );
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
