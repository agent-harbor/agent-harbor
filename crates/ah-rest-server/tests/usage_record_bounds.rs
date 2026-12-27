// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Every usage record a producer builds is one the hub takes
//! (`specs/LLM-Request-Capture.md` LRC-AREQ1, "Records within the hub's
//! bounds"; M2j of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The records come from the one constructor (`ah_llm_usage::usage_event`)
//! and are checked by the hub's own `proxy_usage::validate`, after a round
//! trip through the JSON a post carries.
//!
//! # Mocks
//!
//! None.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_llm_usage::{CapturedUsage, UsageSource, captured_token_usage, usage_event};
use ah_rest_api_contract::{LlmProxyUsageItem, SessionLlmUsageEvent, TokenUsage};
use ah_rest_server::proxy_usage::{UsageItemError, validate};
use serde_json::{Map, Value, json};

const SESSION: &str = "ses-bounds";

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-usage-record-bounds");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// What the hub's check says of `record` in a post, as the hub reads it.
fn hub_says(record: &SessionLlmUsageEvent) -> Result<(), UsageItemError> {
    let item = LlmProxyUsageItem {
        capture_session_id: "cs-1".into(),
        ah_session_id: SESSION.into(),
        device_id: "dev".into(),
        token_sha256: "ab".repeat(32),
        seq: Some(1),
        record: Some(record.clone()),
    };
    let posted = serde_json::to_string(&item).expect("JSON");
    validate(&serde_json::from_str(&posted).expect("the hub parses the item"))
}

/// The scalar counts of a record: its usage without the two parts a record
/// may give up.
fn scalar_counts(record: &SessionLlmUsageEvent) -> TokenUsage {
    let mut usage = record.usage.as_deref().expect("usage").clone();
    usage.modality_details.clear();
    usage.raw_provider_usage_json = None;
    usage
}

/// What one capture reports; [`Capture::as_captured`] is its producer's view.
#[derive(Clone)]
struct Capture {
    request_id: Vec<u8>,
    role: Vec<u8>,
    model: Vec<u8>,
    raw: Vec<u8>,
    account: Vec<u8>,
    headers: Vec<u8>,
    host: Vec<u8>,
}

impl Default for Capture {
    fn default() -> Self {
        Self {
            request_id: b"req_1".to_vec(),
            role: b"main".to_vec(),
            model: b"claude-opus-5-5".to_vec(),
            raw: serde_json::to_vec(&json!({
                "input_tokens": 21, "cache_read_input_tokens": 400,
                "cache_creation_input_tokens": 30, "output_tokens": 9,
                "server_tool_use": {"web_search_requests": 2},
            }))
            .expect("JSON"),
            account: b"work".to_vec(),
            headers: br#"{"x-codex-primary-used-percent":"1"}"#.to_vec(),
            host: b"api.anthropic.com".to_vec(),
        }
    }
}

impl Capture {
    fn as_captured(&self) -> CapturedUsage<'_> {
        CapturedUsage {
            request_id: &self.request_id,
            role: &self.role,
            model: &self.model,
            raw_usage_json: &self.raw,
            input_tokens: 21,
            output_tokens: 9,
            account: &self.account,
            window_headers_json: &self.headers,
            session_id: SESSION.as_bytes(),
            provider_host: &self.host,
            started_at_ns: 1_000_000_000,
            completed_at_ns: 2_000_000_000,
            first_usage_at_ns: 1_500_000_000,
            context_window_tokens: Some(200_000),
            estimated: false,
        }
    }

    /// The record as it is before bounding: every field as captured.
    fn unbounded(&self, source: UsageSource) -> SessionLlmUsageEvent {
        // Without a provider id the producer derives one, which names the
        // session and the model.
        let request_id = if self.request_id.is_empty() {
            format!(
                "ah-{}:{SESSION}:{}:1000000000:2000000000",
                source.as_str(),
                String::from_utf8_lossy(&self.model)
            )
            .into_bytes()
        } else {
            self.request_id.clone()
        };
        SessionLlmUsageEvent {
            request_id,
            role: self.role.clone(),
            model: self.model.clone(),
            usage: captured_token_usage(&self.raw, 21, 9).map(Arc::new),
            source: source.as_str().as_bytes().to_vec(),
            account: Some(self.account.clone()),
            window_headers: Some(self.headers.clone()),
            session_id: Some(SESSION.as_bytes().to_vec()),
            provider_host: Some(self.host.clone()),
            started_at_ms: 1_000,
            completed_at_ms: 2_000,
            timestamp: 2,
            first_usage_at_ms: 1_500,
            context_window_tokens: Some(200_000),
            ..SessionLlmUsageEvent::default()
        }
    }
}

/// A Gemini object of `count` per-modality counts, of one modality or each
/// of its own.
fn modalities(count: usize, distinct: bool) -> Vec<u8> {
    let details = (0..count)
        .map(|i| {
            let name = if distinct {
                format!("M{i:04}")
            } else {
                "TEXT".to_string()
            };
            json!({"modality": name, "tokenCount": 1})
        })
        .collect::<Vec<_>>();
    serde_json::to_vec(&json!({
        "promptTokenCount": 21, "candidatesTokenCount": 9, "thoughtsTokenCount": 4,
        "cachedContentTokenCount": 12, "promptTokensDetails": details,
    }))
    .expect("JSON")
}

fn headers(count: usize, value: &str) -> Vec<u8> {
    let map = (0..count)
        .map(|i| (format!("x-codex-h{i:03}"), json!(value)))
        .collect::<Map<String, Value>>();
    serde_json::to_vec(&map).expect("JSON")
}

/// Each capture over a bound, with the field the hub names when it is not
/// brought under it.
fn captures_over_each_bound() -> Vec<(&'static str, Capture, &'static str)> {
    let long = |byte: u8| vec![byte; 300];
    let base = Capture::default;
    // The worst text for JSON: every byte takes six.
    let control = vec![1u8; 300];
    let large_object = serde_json::to_vec(&json!({
        "input_tokens": 21, "output_tokens": 9, "speed": "fast", "pad": "p".repeat(20_000),
    }))
    .expect("JSON");
    let mut all_at_once: Value = serde_json::from_slice(&modalities(1_000, true)).expect("JSON");
    all_at_once["speed"] = json!("s".repeat(1_000));
    all_at_once["inference_geo"] = json!("\u{1}".repeat(170));
    let names = |i: usize| format!("{i}{}", "\u{1}".repeat(200));
    for i in 0..20 {
        all_at_once[names(i)] = json!("v".repeat(1_000));
    }
    vec![
        (
            "the object",
            Capture {
                raw: large_object,
                ..base()
            },
            "usage.raw_provider_usage_json",
        ),
        (
            "an object that is not JSON",
            Capture {
                raw: vec![0xff; 20_000],
                ..base()
            },
            "usage.raw_provider_usage_json",
        ),
        // The hub reads an array of byte values as those bytes, and a JSON
        // string as its text; both take more when it writes them again.
        (
            "an array of byte values",
            Capture {
                raw: serde_json::to_vec(&vec![1; 8_000]).expect("JSON"),
                ..base()
            },
            "record",
        ),
        (
            "a JSON string with numbers in it",
            Capture {
                raw: serde_json::to_vec(&format!("[{}1e15]", "1e15,".repeat(3_190))).expect("JSON"),
                ..base()
            },
            "record",
        ),
        (
            "headers in a JSON string",
            Capture {
                headers: serde_json::to_vec(&String::from_utf8(headers(65, "1")).expect("UTF-8"))
                    .expect("JSON"),
                ..base()
            },
            "windowHeaders",
        ),
        (
            "headers by count",
            Capture {
                headers: headers(65, "1"),
                ..base()
            },
            "windowHeaders",
        ),
        (
            "headers by bytes",
            Capture {
                headers: headers(20, &"h".repeat(500)),
                ..base()
            },
            "windowHeaders",
        ),
        (
            "the request id",
            Capture {
                request_id: long(b'i'),
                ..base()
            },
            "requestId",
        ),
        (
            "a derived request id",
            Capture {
                request_id: Vec::new(),
                model: vec![b'm'; 250],
                ..base()
            },
            "requestId",
        ),
        (
            "the role",
            Capture {
                role: long(b'r'),
                ..base()
            },
            "role",
        ),
        (
            "the model",
            Capture {
                model: long(b'm'),
                ..base()
            },
            "model",
        ),
        (
            "the account",
            Capture {
                account: long(b'a'),
                ..base()
            },
            "account",
        ),
        (
            "the host",
            Capture {
                host: long(b'h'),
                ..base()
            },
            "providerHost",
        ),
        (
            "text that is not UTF-8",
            Capture {
                account: vec![0xff; 100],
                ..base()
            },
            "account",
        ),
        (
            "per-modality counts of one modality",
            Capture {
                raw: modalities(420, false),
                ..base()
            },
            "record",
        ),
        (
            "per-modality counts of many modalities",
            Capture {
                raw: modalities(420, true),
                ..base()
            },
            "record",
        ),
        (
            "all at once",
            Capture {
                request_id: control.clone(),
                role: control.clone(),
                model: control.clone(),
                raw: serde_json::to_vec(&all_at_once).expect("JSON"),
                account: control.clone(),
                headers: headers(90, &"h".repeat(300)),
                host: control,
            },
            "requestId",
        ),
    ]
}

#[test]
fn every_record_a_producer_builds_is_within_the_hubs_bounds() {
    let mut log = TestLog::new("every_record_a_producer_builds_is_within_the_hubs_bounds");
    let sources = [
        UsageSource::RemoteProxy,
        UsageSource::LocalProxy,
        UsageSource::Transcript,
    ];
    for source in sources {
        // Control: an ordinary record is one the hub takes either way.
        let ordinary = Capture::default();
        assert_eq!(hub_says(&ordinary.unbounded(source)), Ok(()));
        assert_eq!(
            usage_event(&ordinary.as_captured(), source),
            ordinary.unbounded(source)
        );
        // A JSON string over the bound only as it is sent: the hub takes it, and
        // its text would take more than the bound if it were sent instead.
        let text = format!("[{}1e15{}]", "1e15,".repeat(1_000), "\n".repeat(7_000));
        let string = Capture {
            raw: serde_json::to_vec(&text).expect("JSON"),
            ..Capture::default()
        };
        assert!(string.raw.len() > 16 * 1024);
        assert_eq!(hub_says(&string.unbounded(source)), Ok(()));
        assert_eq!(
            usage_event(&string.as_captured(), source),
            string.unbounded(source)
        );
        for (what, capture, field) in captures_over_each_bound() {
            let unbounded = capture.unbounded(source);
            assert_eq!(
                hub_says(&unbounded),
                Err(UsageItemError::Oversized(field)),
                "{what}, {source:?}: refused without bounding"
            );
            if field == "record" {
                assert!(capture.raw.len() <= 16 * 1024, "{what}: the object fits");
            }
            let record = usage_event(&capture.as_captured(), source);
            log.line(format!(
                "{what}, {source:?}: {} to {} bytes",
                serde_json::to_vec(&unbounded).expect("JSON").len(),
                serde_json::to_vec(&record).expect("JSON").len()
            ));
            assert_eq!(hub_says(&record), Ok(()), "{what}, {source:?}");
            assert_eq!(
                scalar_counts(&record),
                scalar_counts(&unbounded),
                "{what}, {source:?}: every scalar count"
            );
        }
    }
}
