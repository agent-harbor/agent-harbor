// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of a record's bounds (LRC-AREQ1, "Records within the hub's
//! bounds"). No mocks: records as the producers build them. That the hub
//! takes them is `crates/ah-rest-server/tests/usage_record_bounds.rs`.

use super::*;
use crate::{CapturedUsage, UsageSource, usage_event, usage_record};
use ah_llm_cost::live_usage::RequestRole;
use ah_llm_cost::session_cost::RealCostBasis;
use ah_rest_api_contract::{LlmProxyUsageBatch, LlmProxyUsageItem, TokenUsage, TokenUsagePhase};
use serde_json::json;

fn json_len(record: &SessionLlmUsageEvent) -> usize {
    serde_json::to_vec(record).expect("JSON").len()
}

/// An ordinary remote record of `raw`.
fn record_of(raw: &[u8]) -> SessionLlmUsageEvent {
    SessionLlmUsageEvent {
        request_id: b"req_1".to_vec(),
        role: b"main".to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work".to_vec()),
        window_headers: Some(br#"{ "x-codex-primary-used-percent": "1" }"#.to_vec()),
        session_id: Some(b"ses".to_vec()),
        provider_host: Some(b"api.anthropic.com".to_vec()),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(5),
            output_tokens: Some(9),
            raw_provider_usage_json: Some(raw.to_vec()),
            ..TokenUsage::default()
        })),
        started_at_ms: 1_000,
        completed_at_ms: 2_000,
        timestamp: 2,
        ..SessionLlmUsageEvent::default()
    }
}

/// `usage`'s object of exactly `bytes` bytes.
fn object_of(bytes: usize) -> Vec<u8> {
    let empty = br#"{"pad":""}"#.len();
    format!(r#"{{"pad":"{}"}}"#, "p".repeat(bytes - empty)).into_bytes()
}

/// A usage object of exactly `levels` nested levels, all of them in `deep`.
fn nested_object(levels: usize) -> Value {
    let deep = (1..levels).fold(json!(1), |inner, _| json!([inner]));
    json!({"input_tokens": 5, "output_tokens": 9, "speed": "fast", "deep": deep})
}

/// `count` headers whose JSON takes `bytes` bytes.
fn headers_of(count: usize, bytes: usize) -> Vec<u8> {
    let mut map = (1..count)
        .map(|i| (format!("x-codex-h{i:03}"), json!("1")))
        .collect::<Map<_, _>>();
    map.insert("x-codex-pad".into(), json!(""));
    let rest = serde_json::to_vec(&map).expect("JSON").len();
    map.insert("x-codex-pad".into(), json!("p".repeat(bytes - rest)));
    serde_json::to_vec(&map).expect("JSON")
}

/// A record of exactly `bytes` bytes of JSON, by the name of its one
/// per-modality count.
fn record_of_size(bytes: usize) -> SessionLlmUsageEvent {
    let named = |name: String| {
        let mut record = record_of(br#"{"input_tokens":5}"#);
        Arc::make_mut(record.usage.as_mut().expect("usage")).modality_details =
            vec![ModalityTokenUsage {
                phase: TokenUsagePhase::Input,
                modality: name.into_bytes(),
                tokens: 5,
            }];
        record
    };
    let rest = json_len(&named(String::new()));
    named("m".repeat(bytes - rest))
}

/// A name and a record at the bound of one field, and that record one past it.
fn at_and_past_each_bound() -> Vec<(&'static str, SessionLlmUsageEvent, SessionLlmUsageEvent)> {
    type Set = fn(&mut SessionLlmUsageEvent, usize);
    let texts: [(&'static str, Set); 6] = [
        ("requestId", |r, n| r.request_id = vec![b'i'; n]),
        ("role", |r, n| r.role = vec![b'r'; n]),
        ("source", |r, n| r.source = vec![b's'; n]),
        ("model", |r, n| r.model = vec![b'm'; n]),
        ("account", |r, n| r.account = Some(vec![b'a'; n])),
        ("providerHost", |r, n| r.provider_host = Some(vec![b'h'; n])),
    ];
    let with = |set: &dyn Fn(&mut SessionLlmUsageEvent)| {
        let mut record = record_of(br#"{"input_tokens":5}"#);
        set(&mut record);
        record
    };
    let mut cases = texts
        .into_iter()
        .map(|(name, set)| {
            (
                name,
                with(&|r| set(r, LLM_USAGE_TEXT_MAX)),
                with(&|r| set(r, LLM_USAGE_TEXT_MAX + 1)),
            )
        })
        .collect::<Vec<_>>();
    let headers = |count, bytes| with(&|r| r.window_headers = Some(headers_of(count, bytes)));
    cases.push((
        "the number of window headers",
        headers(LLM_USAGE_WINDOW_HEADERS_MAX, 4_000),
        headers(LLM_USAGE_WINDOW_HEADERS_MAX + 1, 4_000),
    ));
    cases.push((
        "the bytes of window headers",
        headers(3, LLM_USAGE_WINDOW_HEADERS_BYTES_MAX),
        headers(3, LLM_USAGE_WINDOW_HEADERS_BYTES_MAX + 1),
    ));
    cases.push((
        "the object",
        record_of(&object_of(LLM_USAGE_RAW_USAGE_BYTES_MAX)),
        record_of(&object_of(LLM_USAGE_RAW_USAGE_BYTES_MAX + 1)),
    ));
    let nested = |levels| record_of(nested_object(levels).to_string().as_bytes());
    cases.push(("the object's nesting", nested(112), nested(113)));
    cases.push((
        "the record",
        record_of_size(LLM_USAGE_RECORD_BYTES_MAX),
        record_of_size(LLM_USAGE_RECORD_BYTES_MAX + 1),
    ));
    cases
}

/// Ordinary records, and records with one field exactly at its bound, stay
/// byte for byte what they were; one byte more is changed, and bounding what
/// came of it changes nothing further.
#[test]
fn a_record_under_the_bounds_is_unchanged() {
    // The provider's own whitespace and member order are kept.
    let raw = br#"{ "output_tokens": 9, "input_tokens": 5, "speed": "fast" }"#;
    let event = usage_event(
        &CapturedUsage {
            request_id: b"req_1",
            role: b"main",
            model: b"claude-opus-5-5",
            raw_usage_json: raw,
            input_tokens: 5,
            output_tokens: 9,
            window_headers_json: br#"{ "x-codex-primary-used-percent": "1" }"#,
            ..CapturedUsage::default()
        },
        UsageSource::RemoteProxy,
    );
    let usage = event.usage.as_deref().expect("usage");
    assert_eq!(usage.raw_provider_usage_json.as_deref(), Some(&raw[..]));
    assert_eq!(
        event.window_headers.as_deref(),
        Some(&br#"{ "x-codex-primary-used-percent": "1" }"#[..])
    );

    for (what, at, past) in at_and_past_each_bound() {
        let mut bounded = at.clone();
        assert!(!bound_usage_event(&mut bounded), "{what}: at the bound");
        assert_eq!(bounded, at, "{what}: at the bound");
        let mut bounded = past.clone();
        assert!(bound_usage_event(&mut bounded), "{what}: past the bound");
        assert_ne!(bounded, past, "{what}: past the bound");
        let once = bounded.clone();
        assert!(!bound_usage_event(&mut bounded), "{what}: bounded twice");
        assert_eq!(bounded, once, "{what}: bounded twice");
    }
}

/// An over-long text ends in `…`, cut at a character boundary; an over-long
/// request id becomes its digest, the same whichever producer sees it.
#[test]
fn an_over_long_text_is_cut_and_a_request_id_digested() {
    let mut record = record_of(b"{}");
    // 252 bytes and then two-byte characters: the cut falls inside one.
    record.model = format!("{}{}", "m".repeat(252), "é".repeat(20)).into_bytes();
    record.account = Some(vec![0xff; 100]);
    record.request_id = vec![b'i'; 300];
    assert!(bound_usage_event(&mut record));
    assert_eq!(record.model, format!("{}…", "m".repeat(252)).into_bytes());
    // 100 invalid bytes are 300 bytes of UTF-8 for the hub.
    let account = String::from_utf8(record.account.clone().expect("account")).expect("UTF-8");
    assert!(account.ends_with('…') && account.len() <= LLM_USAGE_TEXT_MAX);
    let id = record.request_id_str().into_owned();
    assert!(id.starts_with("ah-sha256:") && id.len() == 10 + 64, "{id}");

    let mut transcript = record_of(b"{}");
    transcript.source = b"transcript".to_vec();
    transcript.request_id = vec![b'i'; 300];
    assert!(bound_usage_event(&mut transcript));
    assert_eq!(transcript.request_id_str(), id);
    let mut other = record_of(b"{}");
    other.request_id = [vec![b'i'; 299], vec![b'j']].concat();
    assert!(bound_usage_event(&mut other));
    assert_ne!(other.request_id_str(), id);
}

/// An object over its bound only by the provider's whitespace loses nothing
/// and is not marked as reduced.
#[test]
fn whitespace_goes_before_any_member() {
    let whole = json!({"input_tokens": 5, "note": "n".repeat(9_000)});
    let spaced = format!("{}{}", " ".repeat(9_000), whole).into_bytes();
    let mut record = record_of(&spaced);
    assert!(bound_usage_event(&mut record));
    let usage = record.usage.as_deref().expect("usage");
    let raw = usage.raw_provider_usage_json.as_deref().expect("object");
    assert_eq!(serde_json::from_slice::<Value>(raw).expect("JSON"), whole);
    assert_eq!(ah_llm_cost::raw_usage_reduction(raw), None);
}

/// The plan's windows are the last headers given up, the entry counts the
/// others, and a record that lost every header of its plan is still one of a
/// subscription, not of an API key.
#[test]
fn the_plan_windows_are_kept_first() {
    let mut headers = (0..200)
        .map(|i| (format!("x-codex-a{i:03}"), json!("1")))
        .collect::<Map<_, _>>();
    let plan = [
        "anthropic-ratelimit-unified-5h-utilization",
        "x-codex-primary-used-percent",
        "x-codex-secondary-used-percent",
    ];
    for name in plan {
        headers.insert(name.into(), json!("0.5"));
    }
    let mut record = record_of(b"{}");
    record.window_headers = Some(serde_json::to_vec(&headers).expect("JSON"));
    assert!(bound_usage_event(&mut record));
    let read = usage_record(&record);
    let kept = read.window_headers.clone().expect("headers");
    assert_eq!(kept.len(), LLM_USAGE_WINDOW_HEADERS_MAX);
    for name in plan {
        assert_eq!(kept[name], "0.5", "{name}");
    }
    assert_eq!(
        kept[OMITTED_HEADERS_ENTRY],
        (203 - (LLM_USAGE_WINDOW_HEADERS_MAX - 1)).to_string()
    );

    // One header larger than the bound: nothing of the plan can be kept.
    let huge = json!({"x-codex-primary-used-percent": "9".repeat(9_000)});
    let mut record = record_of(b"{}");
    record.window_headers = Some(serde_json::to_vec(&huge).expect("JSON"));
    assert!(bound_usage_event(&mut record));
    let mut read = usage_record(&record);
    assert_eq!(
        read.window_headers.as_ref().expect("headers").keys().collect::<Vec<_>>(),
        [OMITTED_HEADERS_ENTRY]
    );
    assert_eq!(read.role, RequestRole::Main);
    assert_eq!(RealCostBasis::of(&read), RealCostBasis::PlanWithoutEstimate);
    // Control: the same proxy record without any header is an API key's.
    read.window_headers = None;
    assert_eq!(RealCostBasis::of(&read), RealCostBasis::ApiKey);
}

/// A record over its own bound gives up detail in the specified order and
/// only as far as needed.
#[test]
fn a_record_over_its_bound_gives_up_detail_in_order() {
    let details = |count: usize, distinct: bool| {
        (0..count)
            .map(|i| ModalityTokenUsage {
                phase: TokenUsagePhase::Input,
                modality: if distinct {
                    format!("M{i:04}").into_bytes()
                } else {
                    b"TEXT".to_vec()
                },
                tokens: 2,
            })
            .collect::<Vec<_>>()
    };
    let bounded = |raw: &[u8], details: Vec<ModalityTokenUsage>| {
        let mut record = record_of(raw);
        Arc::make_mut(record.usage.as_mut().expect("usage")).modality_details = details;
        assert!(json_len(&record) > LLM_USAGE_RECORD_BYTES_MAX, "over");
        assert!(bound_usage_event(&mut record));
        assert!(json_len(&record) <= LLM_USAGE_RECORD_BYTES_MAX);
        let usage = record.usage.as_deref().expect("usage").clone();
        assert_eq!(
            (usage.input_tokens, usage.output_tokens),
            (Some(5), Some(9))
        );
        let raw = usage.raw_provider_usage_json.clone().expect("object");
        (usage.modality_details, raw)
    };

    // Entries of one phase and modality are added up; the object stays.
    let raw = object_of(12_000);
    let (kept, object) = bounded(&raw, details(600, false));
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].tokens, 1_200);
    assert_eq!(object, raw);

    // Distinct modalities: the object gives up members, the counts stay.
    let raw = serde_json::to_vec(&json!({"speed": "fast", "small": 1, "pad": "p".repeat(12_000)}))
        .expect("JSON");
    let (kept, object) = bounded(&raw, details(500, true));
    assert_eq!(kept, details(500, true));
    let says = ah_llm_cost::raw_usage_reduction(&object).expect("reduced");
    assert_eq!((says.omitted_count, says.omitted_modality_details), (1, 0));
    assert_eq!(says.omitted, ["pad"]);
    let object: Value = serde_json::from_slice(&object).expect("JSON");
    assert_eq!(
        (&object["speed"], &object["small"]),
        (&json!("fast"), &json!(1))
    );

    // The counts alone are over the bound: they go, and the object says how
    // many there were.
    let (kept, object) = bounded(&raw, details(1_000, true));
    assert!(kept.is_empty());
    let says = ah_llm_cost::raw_usage_reduction(&object).expect("reduced");
    assert_eq!(says.omitted_modality_details, 1_000);
    assert_eq!(says.original_bytes, raw.len() as u64);
    let object: Value = serde_json::from_slice(&object).expect("JSON");
    // Without the counts the object fits whole again, beside its marker.
    assert_eq!(says.omitted_count, 0);
    assert_eq!(object["speed"], "fast");
    assert_eq!(object["pad"], "p".repeat(12_000));
}

/// Whether the hub's JSON parser reads a post whose record carries `usage`.
fn hub_reads(usage: &Value) -> bool {
    let post = LlmProxyUsageBatch {
        items: vec![LlmProxyUsageItem {
            capture_session_id: "cs".into(),
            ah_session_id: "ses".into(),
            device_id: "device".into(),
            token_sha256: "0".repeat(64),
            seq: Some(1),
            record: Some(record_of(usage.to_string().as_bytes())),
        }],
    };
    let sent = serde_json::to_vec(&post).expect("JSON");
    serde_json::from_slice::<LlmProxyUsageBatch>(&sent).is_ok()
}

/// Per-modality counts that alone are over the record's bound.
fn many_details() -> Vec<ModalityTokenUsage> {
    (0..1_000)
        .map(|i| ModalityTokenUsage {
            phase: TokenUsagePhase::Input,
            modality: format!("M{i:04}").into_bytes(),
            tokens: 2,
        })
        .collect()
}

/// A small member nested too deeply for the post is left out, counted and
/// named; the other members, the counts and the priced members stay.
#[test]
fn a_member_nested_too_deeply_for_the_post_is_left_out() {
    // The parser's limit and the levels of the post are the ones the bound of
    // 112 is derived from.
    assert!(hub_reads(&nested_object(127 - 5)));
    assert!(!hub_reads(&nested_object(127 - 5 + 1)));

    let whole = nested_object(124).to_string();
    let mut record = record_of(whole.as_bytes());
    assert!(bound_usage_event(&mut record));
    let usage = record.usage.as_deref().expect("usage");
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(5), Some(9))
    );
    let raw = usage.raw_provider_usage_json.as_deref().expect("object");
    let says = ah_llm_cost::raw_usage_reduction(raw).expect("reduced");
    assert_eq!((says.omitted_count, says.omitted), (1, vec!["deep".into()]));
    assert_eq!(says.original_bytes, whole.len() as u64);
    let mut object: Map<String, Value> = serde_json::from_slice(raw).expect("object");
    assert!(hub_reads(&Value::Object(object.clone())));
    object.remove("ah_reduced");
    assert_eq!(
        Value::Object(object),
        json!({"input_tokens": 5, "output_tokens": 9, "speed": "fast"})
    );

    // A JSON text is read by the hub as the document it holds, and is reduced
    // like it, also when the record is over its own bound.
    let mut text = record_of(json!(whole).to_string().as_bytes());
    assert!(bound_usage_event(&mut text));
    let usage = text.usage.as_deref().expect("usage");
    assert_eq!(usage.raw_provider_usage_json.as_deref(), Some(raw));
    let mut text = record_of(json!(whole).to_string().as_bytes());
    Arc::make_mut(text.usage.as_mut().expect("usage")).modality_details = many_details();
    assert!(bound_usage_event(&mut text));
    let usage = text.usage.as_deref().expect("usage");
    let raw = usage.raw_provider_usage_json.as_deref().expect("object");
    let object: Value = serde_json::from_slice(raw).expect("object");
    assert_eq!(object["input_tokens"], 5);
    assert_eq!(object["speed"], "fast");
    // So is a text nested past the parser's limit.
    let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
    let beyond = format!(r#"{{"input_tokens":5,"speed":"fast","deep":{deep}}}"#);
    let mut text = record_of(json!(beyond).to_string().as_bytes());
    assert!(bound_usage_event(&mut text));
    let usage = text.usage.as_deref().expect("usage");
    let raw = usage.raw_provider_usage_json.as_deref().expect("object");
    let object: Value = serde_json::from_slice(raw).expect("object");
    assert_eq!(
        (&object["input_tokens"], &object["speed"]),
        (&json!(5), &json!("fast"))
    );
    assert_eq!(object["ah_reduced"]["omitted"], json!(["deep"]));

    // A record that is over its own bound too does not get the member back.
    let mut both = record_of(whole.as_bytes());
    Arc::make_mut(both.usage.as_mut().expect("usage")).modality_details = many_details();
    assert!(bound_usage_event(&mut both));
    let usage = both.usage.as_deref().expect("usage");
    let raw = usage.raw_provider_usage_json.as_deref().expect("object");
    let says = ah_llm_cost::raw_usage_reduction(raw).expect("reduced");
    assert_eq!(says.omitted, ["deep"]);
    assert_eq!(says.omitted_modality_details, 1_000);
}

/// The object of the record a producer builds from `usage`; bounding the
/// record again leaves it as it is.
fn built_object(usage: &Value) -> Vec<u8> {
    let raw = usage.to_string().into_bytes();
    let record = usage_event(
        &CapturedUsage {
            request_id: b"req_1",
            raw_usage_json: &raw,
            input_tokens: 5,
            output_tokens: 9,
            ..CapturedUsage::default()
        },
        UsageSource::RemoteProxy,
    );
    let mut again = record.clone();
    assert!(!bound_usage_event(&mut again), "bounded twice");
    assert_eq!(again, record);
    let usage = record.usage.as_deref().expect("usage");
    usage.raw_provider_usage_json.clone().expect("object")
}

/// A provider's own member with the marker's name is kept under another name,
/// so a reader finds a marker only where Agent Harbor reduced the object.
#[test]
fn a_providers_own_marker_member_is_not_read_as_ours() {
    // Shaped as a marker, so it would be read as one.
    let theirs = json!({"original_bytes": 7, "omitted_count": 1, "omitted": ["x"]});
    let small = json!({"input_tokens": 5, "output_tokens": 9, "ah_reduced": theirs});
    let reads = |usage: &Value| ah_llm_cost::raw_usage_reduction(usage.to_string().as_bytes());
    assert_eq!(reads(&small).expect("a marker").original_bytes, 7);

    // Under the bound: every member is there and none reads as a marker.
    let mut taken = small.clone();
    taken["provider_ah_reduced"] = json!("theirs too");
    let around = json!({"id": "resp_1", "ah_reduced": theirs, "usage": small});
    let cases = [
        (
            &small,
            json!({"input_tokens": 5, "output_tokens": 9, "provider_ah_reduced": theirs}),
        ),
        (
            &taken,
            json!({"input_tokens": 5, "output_tokens": 9, "provider_ah_reduced": "theirs too",
                   "provider_provider_ah_reduced": theirs}),
        ),
        (
            &around,
            json!({"id": "resp_1", "provider_ah_reduced": theirs,
                   "usage": {"input_tokens": 5, "output_tokens": 9,
                             "provider_ah_reduced": theirs}}),
        ),
    ];
    for (usage, expected) in cases {
        let built = built_object(usage);
        assert_eq!(ah_llm_cost::raw_usage_reduction(&built), None, "{usage}");
        let built: Value = serde_json::from_slice(&built).expect("JSON");
        assert_eq!(built, expected);
    }

    // Over the bound: the marker is ours and the provider's member is kept.
    let mut large = small.clone();
    large["pad"] = json!("p".repeat(LLM_USAGE_RAW_USAGE_BYTES_MAX));
    for usage in [large.clone(), json!({"response": {"usage": large}})] {
        let built = built_object(&usage);
        let says = ah_llm_cost::raw_usage_reduction(&built).expect("reduced");
        assert_eq!((says.omitted_count, says.omitted), (1, vec!["pad".into()]));
        assert!(says.original_bytes > LLM_USAGE_RAW_USAGE_BYTES_MAX as u64);
        let built: Value = serde_json::from_slice(&built).expect("JSON");
        assert_eq!(built["provider_ah_reduced"], theirs);
    }
}
