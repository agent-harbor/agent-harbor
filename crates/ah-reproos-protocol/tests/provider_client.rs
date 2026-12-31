// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider client's requests and response decoding.
//!
//! Request bytes are checked against their exact deterministic CBOR
//! encodings. The round-trip test runs the client over a real Unix
//! `socketpair`. The other end is a scripted host thread that answers with
//! responses shaped as the reference host (reprobuild
//! `repro_agent_protocol/wire.nim`) encodes them. A scripted peer is used
//! because the reference host is a Nim program in another repository;
//! what is under test here is this client's framing and decoding, and the
//! response shapes are fixed by that file. Wire agreement on records and
//! identities is proven separately by the conformance corpus.

mod support;

use ah_reproos_protocol::cbor::{self, Value};
#[cfg(windows)]
use ah_reproos_protocol::client::ClientError;
#[cfg(any(unix, windows))]
use ah_reproos_protocol::client::{ProviderClient, ResponseBody, read_frame};
use ah_reproos_protocol::client::{ProviderRequest, decode_response};
use ah_reproos_protocol::{
    Family, Grant, OpStatus, Operation, OperationKind, Plan, RefusalReason, hex, result_id,
};
#[cfg(any(unix, windows))]
use ah_reproos_protocol::{frame, plan_id};
use support::TestLog;

fn sample_plan() -> Plan {
    Plan {
        session_id: "s1-00".into(),
        intent_id: [7u8; 32],
        base_generation: "gen-1".into(),
        operations: vec![Operation::new(OperationKind::BuildRun, "w2")],
        declared_capabilities: vec![Grant::parse("build.run:hello").unwrap()],
        evidence: vec![],
    }
}

#[test]
fn test_reproos_client_request_encodings() {
    let mut log = TestLog::new("test_reproos_client_request_encodings");
    let hello = ProviderRequest::Hello {
        families: vec![Family::Source, Family::Checkout, Family::Source],
    };
    let enc = hex::encode(&hello.encode());
    log.line(format!("hello {enc}"));
    // {"kind": "hello", "protocol": 1, "families": ["checkout.v1", "source.v1"]}
    // with keys in deterministic order: "kind" (4) < "families" (8) =
    // "protocol" (8), then bytewise "families" < "protocol".
    assert_eq!(
        enc,
        concat!(
            "a3",
            "646b696e64",
            "6568656c6c6f",
            "6866616d696c696573",
            "82",
            "6b636865636b6f75742e7631",
            "69736f757263652e7631",
            "6870726f746f636f6c",
            "01"
        ),
        "{}",
        log.hint()
    );
    let exec = ProviderRequest::Execute {
        plan_id: [0xab; 32],
        approval: Some("a-1".into()),
    };
    let v = cbor::decode(&exec.encode()).unwrap();
    assert_eq!(v.get("kind"), Some(&Value::text("plan.execute")));
    assert_eq!(v.get("plan"), Some(&Value::Text("ab".repeat(32))));
    assert_eq!(v.get("approval"), Some(&Value::text("a-1")));
    let exec_without = ProviderRequest::Execute {
        plan_id: [0; 32],
        approval: None,
    };
    let v = cbor::decode(&exec_without.encode()).unwrap();
    assert_eq!(v.get("approval"), None, "{}", log.hint());
    // The submitted plan is the canonical plan map, so the host computes
    // the same PlanId the provider does.
    let submit = ProviderRequest::SubmitPlan(sample_plan());
    let v = cbor::decode(&submit.encode()).unwrap();
    let plan_bytes = cbor::encode(v.get("plan").unwrap());
    assert_eq!(
        ah_reproos_protocol::decode_plan(&plan_bytes).unwrap(),
        sample_plan(),
        "{}",
        log.hint()
    );
}

fn ok(extra: Vec<(&str, Value)>, seq: u64) -> Vec<u8> {
    let mut entries = vec![
        ("outcome", Value::text("ok")),
        ("auditSeq", Value::UInt(seq)),
    ];
    entries.extend(extra);
    cbor::encode(&Value::text_map(entries))
}

#[cfg(unix)]
#[test]
fn test_reproos_client_round_trip_over_a_socket() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let mut log = TestLog::new("test_reproos_client_round_trip_over_a_socket");
    let (client_end, mut host_end) = UnixStream::pair().unwrap();
    let pid = plan_id(&sample_plan());
    let host = std::thread::spawn(move || {
        let mut seen = Vec::new();
        let responses = vec![
            ok(
                vec![(
                    "families",
                    Value::Array(vec![Value::text("build.v1"), Value::text("teleport.v1")]),
                )],
                0,
            ),
            ok(vec![], 1),
            ok(
                vec![
                    ("plan", Value::Bytes(pid.to_vec())),
                    ("approvalRequired", Value::Array(vec![])),
                ],
                2,
            ),
            ok(
                vec![(
                    "results",
                    Value::Array(vec![Value::text_map([
                        ("status", Value::text("completed")),
                        ("detail", Value::text("")),
                        ("output", Value::Bytes(b"built".to_vec())),
                        ("result", Value::Bytes(vec![0x5a; 32])),
                    ])]),
                )],
                4,
            ),
            cbor::encode(&Value::text_map([
                ("outcome", Value::text("refused")),
                ("reason", Value::text("approval-required")),
                ("detail", Value::text("operations @[0]")),
                ("auditSeq", Value::UInt(5)),
            ])),
        ];
        for resp in responses {
            let req = read_frame(&mut host_end).unwrap().expect("a request");
            seen.push(cbor::decode(&req).expect("request is deterministic CBOR"));
            host_end.write_all(&frame(&resp).unwrap()).unwrap();
        }
        seen
    });

    let mut client = ProviderClient::from_stream(client_end);
    let r = client
        .call(&ProviderRequest::Hello {
            families: vec![Family::Build],
        })
        .unwrap();
    assert_eq!(
        r.body,
        ResponseBody::Hello {
            families: vec![Family::Build]
        },
        "an unknown served family is ignored; {}",
        log.hint()
    );
    let r = client
        .call(&ProviderRequest::Attach {
            session: "s1-00".into(),
            secret: "c0ffee".into(),
        })
        .unwrap();
    // This scripted host predates the list of intents and sends none.
    assert_eq!(
        (r.audit_seq, r.body),
        (1, ResponseBody::Attached { intents: None })
    );
    let r = client.call(&ProviderRequest::SubmitPlan(sample_plan())).unwrap();
    let ResponseBody::Submitted {
        plan_id: got,
        approval_required,
    } = r.body
    else {
        panic!("unexpected {:?}; {}", r.body, log.hint());
    };
    assert_eq!(got, pid);
    assert!(approval_required.is_empty());
    let r = client
        .call(&ProviderRequest::Execute {
            plan_id: pid,
            approval: None,
        })
        .unwrap();
    let ResponseBody::Executed { results } = r.body else {
        panic!("unexpected {:?}; {}", r.body, log.hint());
    };
    assert_eq!(results[0].status, OpStatus::Completed);
    assert_eq!(results[0].output, b"built");
    assert_eq!(results[0].result, [0x5a; 32], "{}", log.hint());
    let r = client
        .call(&ProviderRequest::Execute {
            plan_id: pid,
            approval: None,
        })
        .unwrap();
    match r.body {
        ResponseBody::Refused(e) => assert_eq!(e.reason, RefusalReason::ApprovalRequired),
        other => panic!("unexpected {other:?}; {}", log.hint()),
    }
    let seen = host.join().unwrap();
    let kinds: Vec<_> = seen
        .iter()
        .map(|v| match v.get("kind") {
            Some(Value::Text(t)) => t.clone(),
            _ => String::new(),
        })
        .collect();
    log.line(format!("kinds {kinds:?}"));
    assert_eq!(
        kinds,
        [
            "hello",
            "session.attach",
            "plan.submit",
            "plan.execute",
            "plan.execute"
        ],
        "{}",
        log.hint()
    );
}

/// `plan.cancel` is answered as soon as the host reads it, so its response
/// overtakes the execution it cancels; `call_pipelined` matches responses
/// to requests by `requestId` and returns them in request order.
#[cfg(unix)]
#[test]
fn test_reproos_client_pipelines_a_cancellation() {
    use ah_reproos_protocol::client::CancelState;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let log = TestLog::new("test_reproos_client_pipelines_a_cancellation");
    let (client_end, mut host_end) = UnixStream::pair().unwrap();
    let pid = plan_id(&sample_plan());
    let host = std::thread::spawn(move || {
        let execute = read_frame(&mut host_end).unwrap().expect("execute");
        let cancel = read_frame(&mut host_end).unwrap().expect("cancel");
        // The cancellation first, then the execution it stopped.
        let answers = [
            ok(
                vec![
                    ("requestId", Value::UInt(1)),
                    ("state", Value::text("cancelling")),
                ],
                7,
            ),
            ok(
                vec![
                    ("requestId", Value::UInt(0)),
                    (
                        "results",
                        Value::Array(vec![Value::text_map([
                            ("status", Value::text("failed")),
                            ("detail", Value::text("cancelled: by the provider")),
                            ("output", Value::Bytes(vec![])),
                            ("result", Value::Bytes(vec![0x11; 32])),
                        ])]),
                    ),
                ],
                8,
            ),
        ];
        for a in answers {
            host_end.write_all(&frame(&a).unwrap()).unwrap();
        }
        (
            cbor::decode(&execute).unwrap(),
            cbor::decode(&cancel).unwrap(),
        )
    });
    let mut client = ProviderClient::from_stream(client_end);
    let rs = client
        .call_pipelined(&[
            ProviderRequest::Execute {
                plan_id: pid,
                approval: None,
            },
            ProviderRequest::Cancel { plan_id: pid },
        ])
        .unwrap();
    assert_eq!(rs[0].request_id, Some(0));
    assert_eq!(rs[1].request_id, Some(1));
    assert_eq!(
        rs[1].body,
        ResponseBody::Cancel {
            state: CancelState::Cancelling
        },
        "{}",
        log.hint()
    );
    let ResponseBody::Executed { results } = &rs[0].body else {
        panic!("unexpected {:?}; {}", rs[0].body, log.hint());
    };
    assert_eq!(results[0].status, OpStatus::Failed);
    let (execute, cancel) = host.join().unwrap();
    assert_eq!(execute.get("requestId"), Some(&Value::UInt(0)));
    assert_eq!(cancel.get("kind"), Some(&Value::text("plan.cancel")));
    assert_eq!(cancel.get("plan"), Some(&Value::Text(hex::encode(&pid))));
    assert_eq!(
        cancel.get("requestId"),
        Some(&Value::UInt(1)),
        "{}",
        log.hint()
    );
}

#[cfg(unix)]
#[test]
fn test_reproos_client_keeps_host_events_and_reads_typed_result_keys() {
    use ah_reproos_protocol::client::{CapturedIntent, HostEvent};
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let mut log = TestLog::new("test_reproos_client_keeps_host_events_and_reads_typed_result_keys");
    let (client_end, mut host_end) = UnixStream::pair().unwrap();
    let pid = plan_id(&sample_plan());
    let host = std::thread::spawn(move || {
        let _ = read_frame(&mut host_end).unwrap().expect("a request");
        // An event the host sends while the request is outstanding (the
        // consent surface captured an intent), then the response.
        let captured = cbor::encode(&Value::text_map([
            ("kind", Value::text("intent.captured")),
            ("intent", Value::Bytes(vec![9u8; 32])),
            ("text", Value::text("make it blue")),
        ]));
        host_end.write_all(&frame(&captured).unwrap()).unwrap();
        let executed = ok(
            vec![(
                "results",
                Value::Array(vec![Value::text_map([
                    ("status", Value::text("completed")),
                    ("detail", Value::text("generation=gen-2 previous=gen-1")),
                    ("output", Value::Bytes(vec![])),
                    ("result", Value::Bytes(vec![0x5a; 32])),
                    ("generation", Value::text("gen-2")),
                    ("previous", Value::text("gen-1")),
                ])]),
            )],
            7,
        );
        host_end.write_all(&frame(&executed).unwrap()).unwrap();
        // With no request outstanding: the user's decision on a plan.
        let decided = cbor::encode(&Value::text_map([
            ("kind", Value::text("plan.decided")),
            ("plan", Value::Bytes(pid.to_vec())),
            ("decision", Value::text("approved")),
            ("approval", Value::text("a-1")),
        ]));
        host_end.write_all(&frame(&decided).unwrap()).unwrap();
    });
    let mut client = ProviderClient::from_stream(client_end);
    let r = client
        .call(&ProviderRequest::Execute {
            plan_id: pid,
            approval: None,
        })
        .unwrap();
    log.line(format!("execute {:?}", r.body));
    let ResponseBody::Executed { results } = r.body else {
        panic!("not an execution: {:?}", r.body);
    };
    assert_eq!(results[0].generation.as_deref(), Some("gen-2"));
    assert_eq!(results[0].previous.as_deref(), Some("gen-1"));
    assert_eq!(results[0].workspace, None);
    assert_eq!(results[0].release, None);
    // The event read before the response was kept, not taken for it.
    assert_eq!(
        client.next_event().unwrap(),
        HostEvent::IntentCaptured(CapturedIntent {
            intent: [9u8; 32],
            text: "make it blue".into(),
            context: None,
        })
    );
    assert_eq!(
        client.next_event().unwrap(),
        HostEvent::PlanDecided {
            plan: pid,
            approval: Some("a-1".into()),
        }
    );
    assert!(client.take_events().is_empty());
    host.join().unwrap();
}

#[cfg(unix)]
#[test]
fn test_reproos_client_caps_the_events_it_keeps() {
    use ah_reproos_protocol::client::{ClientError, MAX_PENDING_EVENTS};
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let mut log = TestLog::new("test_reproos_client_caps_the_events_it_keeps");
    let event = frame(&cbor::encode(&Value::text_map([
        ("kind", Value::text("intent.captured")),
        ("intent", Value::Bytes(vec![9u8; 32])),
        ("text", Value::text("again")),
    ])))
    .unwrap();
    let pid = plan_id(&sample_plan());

    // Exactly the cap while one request is outstanding: every event is kept.
    let (client_end, mut host_end) = UnixStream::pair().unwrap();
    let full = event.clone();
    let host = std::thread::spawn(move || {
        let _ = read_frame(&mut host_end).unwrap().expect("a request");
        for _ in 0..MAX_PENDING_EVENTS {
            host_end.write_all(&full).unwrap();
        }
        let answer = ok(vec![("results", Value::Array(vec![]))], 3);
        host_end.write_all(&frame(&answer).unwrap()).unwrap();
    });
    let mut client = ProviderClient::from_stream(client_end);
    client
        .call(&ProviderRequest::Execute {
            plan_id: pid,
            approval: None,
        })
        .unwrap();
    assert_eq!(client.take_events().len(), MAX_PENDING_EVENTS);
    host.join().unwrap();

    // One more: the call fails instead of buffering without bound.
    let (client_end, mut host_end) = UnixStream::pair().unwrap();
    let host = std::thread::spawn(move || {
        let _ = read_frame(&mut host_end).unwrap().expect("a request");
        for _ in 0..=MAX_PENDING_EVENTS {
            if host_end.write_all(&event).is_err() {
                return;
            }
        }
    });
    let mut client = ProviderClient::from_stream(client_end);
    let err = client
        .call(&ProviderRequest::Execute {
            plan_id: pid,
            approval: None,
        })
        .unwrap_err();
    log.line(format!("overflow {err}"));
    assert!(matches!(
        err,
        ClientError::EventBacklog {
            limit: MAX_PENDING_EVENTS
        }
    ));
    drop(client);
    host.join().unwrap();
}

#[test]
fn test_reproos_client_decodes_events_and_refuses_bad_ones() {
    use ah_reproos_protocol::client::{HostEvent, decode_event};
    let rejected = cbor::encode(&Value::text_map([
        ("kind", Value::text("plan.decided")),
        ("plan", Value::Bytes(vec![1u8; 32])),
        ("decision", Value::text("rejected")),
    ]));
    assert_eq!(
        decode_event(&rejected).unwrap(),
        HostEvent::PlanDecided {
            plan: [1u8; 32],
            approval: None,
        }
    );
    for bad in [
        // A response is not an event.
        ok(vec![], 0),
        // An approval without its handle.
        cbor::encode(&Value::text_map([
            ("kind", Value::text("plan.decided")),
            ("plan", Value::Bytes(vec![1u8; 32])),
            ("decision", Value::text("approved")),
        ])),
        cbor::encode(&Value::text_map([
            ("kind", Value::text("plan.decided")),
            ("plan", Value::Bytes(vec![1u8; 31])),
            ("decision", Value::text("rejected")),
        ])),
        cbor::encode(&Value::text_map([("kind", Value::text("plan.vanished"))])),
    ] {
        let e = decode_event(&bad).expect_err("refused");
        assert_eq!(e.reason, RefusalReason::Malformed);
    }
}

#[test]
fn test_reproos_client_refuses_malformed_responses() {
    let mut log = TestLog::new("test_reproos_client_refuses_malformed_responses");
    let req = ProviderRequest::Attach {
        session: "s".into(),
        secret: "x".into(),
    };
    for (name, bytes) in [
        (
            "unknown reason",
            cbor::encode(&Value::text_map([
                ("outcome", Value::text("refused")),
                ("reason", Value::text("because")),
                ("auditSeq", Value::UInt(0)),
            ])),
        ),
        (
            "unknown outcome",
            cbor::encode(&Value::text_map([
                ("outcome", Value::text("maybe")),
                ("auditSeq", Value::UInt(0)),
            ])),
        ),
        (
            "no audit seq",
            cbor::encode(&Value::text_map([("outcome", Value::text("ok"))])),
        ),
        ("not CBOR", vec![0xff]),
    ] {
        log.line(name);
        let err = decode_response(&req, &bytes).unwrap_err();
        assert_eq!(
            err.reason,
            RefusalReason::Malformed,
            "{name}; {}",
            log.hint()
        );
    }
}

fn file_entry(path: &str, item: u8, digest: [u8; 32]) -> Value {
    Value::text_map([
        ("grant", Value::Text(format!("context.file:{path}"))),
        ("item", Value::Bytes(vec![item; 32])),
        ("digest", Value::Bytes(digest.to_vec())),
    ])
}

fn plain_entry(grant: &str) -> Value {
    Value::text_map([("grant", Value::text(grant))])
}

fn captured_with(context: Vec<Value>) -> Value {
    Value::text_map([
        ("kind", Value::text("intent.captured")),
        ("intent", Value::Bytes(vec![9u8; 32])),
        ("text", Value::text("fix this")),
        ("context", Value::Array(context)),
    ])
}

/// What an intent cites arrives whole, and a list that could be read two
/// ways is refused, both in the event and in the attach response.
#[test]
fn test_reproos_client_reads_context_entries_and_refuses_bad_ones() {
    use ah_reproos_protocol::client::{HostEvent, ResponseBody, decode_event};
    use ah_reproos_protocol::{ContextEntry, ContextItemRef, Intent, intent_id};
    let mut log = TestLog::new("test_reproos_client_reads_context_entries_and_refuses_bad_ones");
    let attach = ProviderRequest::Attach {
        session: "s".into(),
        secret: "x".into(),
    };
    // Both readings of one list of entries; they must agree.
    let read = |context: Vec<Value>| {
        let event = decode_event(&cbor::encode(&captured_with(context.clone())));
        let listed = Value::text_map([
            ("intent", Value::Bytes(vec![9u8; 32])),
            ("text", Value::text("fix this")),
            ("context", Value::Array(context)),
        ]);
        let answer = decode_response(
            &attach,
            &ok(vec![("intents", Value::Array(vec![listed]))], 1),
        );
        match (event, answer) {
            (Ok(HostEvent::IntentCaptured(a)), Ok(r)) => {
                let ResponseBody::Attached { intents } = r.body else {
                    panic!("unexpected {:?}", r.body);
                };
                assert_eq!(intents.as_deref(), Some(std::slice::from_ref(&a)));
                Ok(a.context.expect("the host sent it"))
            }
            (Err(a), Err(b)) => {
                assert_eq!(a.reason, b.reason);
                Err(a.reason)
            }
            other => panic!("the event and the list disagree: {other:?}"),
        }
    };
    // `context.file` sorts before `context.package` by text and after it
    // by kind: entries are in the order of the text.
    assert_eq!(
        read(vec![
            file_entry("/home/u/a", 1, [2; 32]),
            plain_entry("context.package:hello"),
        ]),
        Ok(vec![
            ContextEntry {
                grant: Grant::parse("context.file:/home/u/a").unwrap(),
                item: Some(ContextItemRef {
                    item: [1; 32],
                    digest: [2; 32],
                }),
            },
            ContextEntry {
                grant: Grant::parse("context.package:hello").unwrap(),
                item: None,
            },
        ]),
        "{}",
        log.hint()
    );
    // An intent's identity does not depend on the order its entries are
    // held in: the encoder writes them in the order above.
    let mut intent = Intent {
        session_id: "s1-00".into(),
        text: "fix this".into(),
        context_items: read(vec![
            file_entry("/home/u/a", 1, [2; 32]),
            plain_entry("context.package:hello"),
        ])
        .unwrap(),
        captured_at: 1,
    };
    let id = intent_id(&intent);
    intent.context_items.reverse();
    assert_eq!(intent_id(&intent), id, "{}", log.hint());
    let mut item_on_selection = file_entry("/home/u/a", 1, [2; 32]);
    let mut extra_key = file_entry("/home/u/a", 1, [2; 32]);
    if let Value::Map(fields) = &mut item_on_selection {
        fields.retain(|(k, _)| *k != Value::text("grant"));
        fields.push((Value::text("grant"), Value::text("context.selection")));
    }
    if let Value::Map(fields) = &mut extra_key {
        fields.push((Value::text("bytes"), Value::Bytes(vec![1])));
    }
    let without_digest = Value::text_map([
        ("grant", Value::text("context.file:/home/u/a")),
        ("item", Value::Bytes(vec![1; 32])),
    ]);
    let short_item = Value::text_map([
        ("grant", Value::text("context.file:/home/u/a")),
        ("item", Value::Bytes(vec![1; 31])),
        ("digest", Value::Bytes(vec![2; 32])),
    ]);
    let files = |n: usize| -> Vec<Value> {
        (0..n).map(|i| file_entry(&format!("/f{i:02}"), 1, [2; 32])).collect()
    };
    assert_eq!(read(vec![]), Ok(vec![]), "{}", log.hint());
    assert_eq!(read(files(64)).unwrap().len(), 64, "{}", log.hint());
    // A listed intent says what its context is; only an older host's event
    // may leave it out (see the test that keeps host events).
    let silent = Value::text_map([
        ("intent", Value::Bytes(vec![9u8; 32])),
        ("text", Value::text("fix this")),
    ]);
    let listed = ok(vec![("intents", Value::Array(vec![silent]))], 1);
    assert_eq!(
        decode_response(&attach, &listed).unwrap_err().reason,
        RefusalReason::Malformed,
        "{}",
        log.hint()
    );
    for (name, context, reason) in [
        (
            "a file without item and digest",
            vec![plain_entry("context.file:/home/u/a")],
            RefusalReason::Malformed,
        ),
        (
            "a file without digest",
            vec![without_digest],
            RefusalReason::Malformed,
        ),
        (
            "an item of 31 bytes",
            vec![short_item],
            RefusalReason::Malformed,
        ),
        (
            "an item under another grant",
            vec![item_on_selection],
            RefusalReason::Malformed,
        ),
        ("an unknown key", vec![extra_key], RefusalReason::Malformed),
        (
            "the order of the vocabulary",
            vec![
                plain_entry("context.package:hello"),
                file_entry("/home/u/a", 1, [2; 32]),
            ],
            RefusalReason::Malformed,
        ),
        (
            "two entries for one grant",
            vec![
                file_entry("/home/u/a", 1, [2; 32]),
                file_entry("/home/u/a", 3, [4; 32]),
            ],
            RefusalReason::Malformed,
        ),
        (
            "a path that is not canonical",
            vec![file_entry("/home/../etc/a", 1, [2; 32])],
            RefusalReason::BadScope,
        ),
        ("65 entries", files(65), RefusalReason::BoundsExceeded),
    ] {
        log.line(name);
        assert_eq!(read(context), Err(reason), "{name}; {}", log.hint());
    }
}

/// Fetched bytes are accepted only when they are the ones the intent cites.
#[test]
fn test_reproos_client_checks_fetched_bytes_against_the_intent() {
    use ah_reproos_protocol::client::ResponseBody;
    use ah_reproos_protocol::{ContextItemRef, context_digest};
    let mut log = TestLog::new("test_reproos_client_checks_fetched_bytes_against_the_intent");
    let cited = context_digest(b"what the user selected");
    let other = context_digest(b"something else");
    let request = ProviderRequest::Fetch {
        session: "s1-00".into(),
        item: ContextItemRef {
            item: [1; 32],
            digest: cited,
        },
    };
    let answer = |bytes: &[u8], digest: [u8; 32]| {
        let fields = vec![
            ("bytes", Value::Bytes(bytes.to_vec())),
            ("digest", Value::Bytes(digest.to_vec())),
        ];
        decode_response(&request, &ok(fields, 3))
    };
    assert_eq!(
        answer(b"what the user selected", cited).unwrap().body,
        ResponseBody::Fetched {
            bytes: b"what the user selected".to_vec()
        },
        "{}",
        log.hint()
    );
    for (name, got) in [
        (
            "other bytes under the cited digest",
            answer(b"something else", cited),
        ),
        (
            "another item, consistent in itself",
            answer(b"something else", other),
        ),
        (
            "the cited bytes under another digest",
            answer(b"what the user selected", other),
        ),
        (
            "no digest",
            decode_response(
                &request,
                &ok(
                    vec![("bytes", Value::Bytes(b"what the user selected".to_vec()))],
                    3,
                ),
            ),
        ),
        (
            "no bytes",
            decode_response(
                &request,
                &ok(vec![("digest", Value::Bytes(cited.to_vec()))], 3),
            ),
        ),
    ] {
        log.line(name);
        assert_eq!(
            got.unwrap_err().reason,
            RefusalReason::Malformed,
            "{name}; {}",
            log.hint()
        );
    }
}

/// Result identities agree with the reference implementation. The expected
/// values were produced by reprobuild `resultIdOf` at agents `0d35bb1dd`
/// (`libs/repro_agent_protocol/src/repro_agent_protocol/canonical.nim`) for
/// exactly these inputs: plan id bytes 0..31, then
/// `(2, source.diff, completed, "3 files changed", "--- a/x\n+++ b/x\n")`
/// and `(0, build.run, failed, "", "")`.
#[test]
fn test_reproos_result_id_matches_reference() {
    let mut log = TestLog::new("test_reproos_result_id_matches_reference");
    let mut plan = [0u8; 32];
    for (i, b) in plan.iter_mut().enumerate() {
        *b = i as u8;
    }
    let diff = result_id(
        &plan,
        2,
        OperationKind::SourceDiff,
        OpStatus::Completed,
        b"3 files changed",
        b"--- a/x\n+++ b/x\n",
    );
    let failed = result_id(
        &plan,
        0,
        OperationKind::BuildRun,
        OpStatus::Failed,
        b"",
        b"",
    );
    log.line(format!("{} {}", hex::encode(&diff), hex::encode(&failed)));
    assert_eq!(
        hex::encode(&diff),
        "82d8a6d2bae100cdb54dfcbd7adffa0214a47928a597e699af13a27d56defdeb",
        "{}",
        log.hint()
    );
    assert_eq!(
        hex::encode(&failed),
        "8f0e216761896e342880d406dcbb68d64d673c6c93f65efdf3f6ea6da5e65a9f",
        "{}",
        log.hint()
    );
}

/// An execute response whose result lacks its identity cannot be cited as
/// evidence, so it is refused rather than accepted with a zero id.
#[test]
fn test_reproos_client_requires_result_ids() {
    let mut log = TestLog::new("test_reproos_client_requires_result_ids");
    let req = ProviderRequest::Execute {
        plan_id: [0; 32],
        approval: None,
    };
    let result_map = |with_id: bool| {
        let mut entries = vec![
            ("status", Value::text("completed")),
            ("detail", Value::text("")),
            ("output", Value::Bytes(vec![])),
        ];
        if with_id {
            entries.push(("result", Value::Bytes(vec![1; 31])));
        }
        Value::text_map(entries)
    };
    for (name, item) in [
        ("missing", result_map(false)),
        ("31 bytes", result_map(true)),
    ] {
        log.line(name);
        let bytes = ok(vec![("results", Value::Array(vec![item]))], 0);
        let err = decode_response(&req, &bytes).unwrap_err();
        assert_eq!(
            err.reason,
            RefusalReason::Malformed,
            "{name}; {}",
            log.hint()
        );
    }
}

/// Windows (spec §"The Windows transport"): `ProviderClient::connect` opens
/// the host's named pipe at identification level, so the host can read the
/// client's user SID from its impersonation token and can never act as
/// it. The other end is a real pipe server in this process that, like the
/// reference host, reads the first frame before it impersonates the
/// client (a pipe server can impersonate only after reading from it).
/// What it checks is the level the client granted; that the reference host
/// refuses other levels and other users is reprobuild's Windows gate.
#[cfg(windows)]
#[test]
fn test_reproos_client_opens_the_host_pipe_at_identification_level() {
    use std::io::Write;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, RevertToSelf, SecurityIdentification, TOKEN_QUERY,
        TokenImpersonationLevel,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    let log = TestLog::new("test_reproos_client_opens_the_host_pipe_at_identification_level");
    let name = format!(
        r"\\.\pipe\ah-reproos-client-test-{}-{}",
        std::process::id(),
        hex::encode(&plan_id(&sample_plan())[..4])
    );
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 name that outlives the call;
    // the remaining arguments are scalars and a null security descriptor.
    let pipe: HANDLE = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            64 * 1024,
            64 * 1024,
            0,
            std::ptr::null(),
        )
    };
    assert_ne!(
        pipe,
        INVALID_HANDLE_VALUE,
        "CreateNamedPipeW; {}",
        log.hint()
    );
    let path = name.clone();
    let client = std::thread::spawn(move || {
        let mut c = ProviderClient::connect(&path).map_err(ClientError::Io)?;
        c.call(&ProviderRequest::Hello {
            families: vec![Family::Checkout],
        })
    });
    // SAFETY: `pipe` is the instance created above; a client that connected
    // before this call makes it fail with ERROR_PIPE_CONNECTED, which is
    // success.
    let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0
        || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
    assert!(connected, "ConnectNamedPipe; {}", log.hint());
    // SAFETY: `pipe` is a valid handle this test owns from here on; the
    // File closes it once.
    let mut host_end = unsafe { std::fs::File::from_raw_handle(pipe as _) };
    let hello = read_frame(&mut host_end).unwrap().expect("hello frame");
    assert_eq!(
        cbor::decode(&hello).unwrap().get("kind"),
        Some(&Value::text("hello"))
    );
    // SAFETY: impersonation is reverted before anything else runs on this
    // thread; the token handle is closed once and the out-parameters are
    // sized for what each call writes.
    let level = unsafe {
        assert_ne!(ImpersonateNamedPipeClient(pipe), 0, "{}", log.hint());
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
        let mut level: i32 = -1;
        let mut len = 0u32;
        if opened != 0 {
            GetTokenInformation(
                token,
                TokenImpersonationLevel,
                (&mut level as *mut i32).cast(),
                std::mem::size_of::<i32>() as u32,
                &mut len,
            );
            CloseHandle(token);
        }
        assert_ne!(RevertToSelf(), 0, "RevertToSelf");
        level
    };
    assert_eq!(level, SecurityIdentification, "{}", log.hint());
    host_end
        .write_all(
            &frame(&ok(
                vec![("families", Value::Array(vec![Value::text("checkout.v1")]))],
                0,
            ))
            .unwrap(),
        )
        .unwrap();
    let response = client.join().unwrap().expect("hello answered");
    assert_eq!(
        response.body,
        ResponseBody::Hello {
            families: vec![Family::Checkout]
        },
        "{}",
        log.hint()
    );
}
