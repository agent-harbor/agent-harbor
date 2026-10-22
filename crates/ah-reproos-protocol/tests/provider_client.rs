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
#[cfg(unix)]
use ah_reproos_protocol::client::{ProviderClient, ResponseBody, read_frame};
use ah_reproos_protocol::client::{ProviderRequest, decode_response};
use ah_reproos_protocol::{
    Family, Grant, OpStatus, Operation, OperationKind, Plan, RefusalReason, hex, result_id,
};
#[cfg(unix)]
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
    assert_eq!((r.audit_seq, r.body), (1, ResponseBody::Ok));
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
