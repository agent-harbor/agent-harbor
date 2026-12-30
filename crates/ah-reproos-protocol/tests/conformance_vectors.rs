// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `test_reproos_protocol_conformance_vectors`: Agent Harbor's provider
//! implementation reproduces every vector of the protocol's v1 conformance
//! corpus byte for byte.
//!
//! The corpus (`tests/fixtures/agent-v1.vectors`) is vendored verbatim
//! from the reference implementation in reprobuild, which generates it.
//! Each vector names an operation, its input (hex bytes or text) and the
//! exact expected output: an identity, a canonical spelling, a grant list
//! or a refusal code (`refuse:<reason>`). A message vector's input is the
//! message in CBOR diagnostic notation and its output the encoded bytes; the
//! client's own encoders and decoders run on those bytes too. Nothing is mocked: every vector
//! runs through the same decode, identity and grant code the client uses.

mod support;

use ah_reproos_protocol::{
    ContextEntry, ContextItemRef, Family, Grant, Refusal, RefusalReason, audit_record_digest,
    cbor::{self, Value},
    client::{
        CancelState, CapturedIntent, HostEvent, ProviderRequest, ResponseBody, decode_event,
        decode_response,
    },
    context_digest, decode_audit_record, decode_intent, decode_operation, decode_plan, frame, hex,
    intent_id, is_canonical_rel_path,
    model::decode_record,
    plan_id, required_grants,
};
use support::TestLog;

const CORPUS: &str = include_str!("fixtures/agent-v1.vectors");

/// How many vectors the vendored corpus holds at least.
const MIN_VECTORS: usize = 130;

#[derive(Debug, Default)]
struct Vector {
    name: String,
    op: String,
    input: String,
    expect: String,
}

/// The corpus format: `key: value` lines, vectors separated by blank lines,
/// `#` comments. A value may be empty (`input: ` or `input:`).
fn parse(text: &str) -> Vec<Vector> {
    let mut out = Vec::new();
    let mut cur = Vector::default();
    let mut open = false;
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        if line.is_empty() {
            if open {
                out.push(std::mem::take(&mut cur));
                open = false;
            }
            continue;
        }
        let (k, v) = match line.find(": ") {
            Some(i) => (&line[..i], &line[i + 2..]),
            None => (line.trim_end_matches(':'), ""),
        };
        open = true;
        match k {
            "name" => cur.name = v.to_string(),
            "op" => cur.op = v.to_string(),
            "input" => cur.input = v.to_string(),
            "expect" => cur.expect = v.to_string(),
            other => panic!("unknown vector field {other:?}"),
        }
    }
    if open {
        out.push(cur);
    }
    out
}

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap_or_else(|| panic!("vector input is not hex: {s}"))
}

/// The CBOR diagnostic notation the message vectors use (RFC 8949 §8):
/// maps, arrays, text, unsigned integers and `h'..'` byte strings.
struct Notation<'a> {
    text: &'a str,
}

impl Notation<'_> {
    fn parse(text: &str) -> Value {
        let mut n = Notation { text };
        let v = n.item();
        assert!(n.text.is_empty(), "trailing notation: {}", n.text);
        v
    }

    fn eat(&mut self, token: &str) -> bool {
        match self.text.strip_prefix(token) {
            Some(rest) => {
                self.text = rest;
                true
            }
            None => false,
        }
    }

    fn until(&mut self, end: char) -> String {
        let i = self.text.find(end).unwrap_or_else(|| panic!("no {end:?} in {}", self.text));
        let s = self.text[..i].to_string();
        assert!(!s.contains('\\'), "escapes are not supported: {s}");
        self.text = &self.text[i + 1..];
        s
    }

    fn item(&mut self) -> Value {
        if self.eat("{") {
            let mut entries = Vec::new();
            while !self.eat("}") {
                assert!(entries.is_empty() || self.eat(", "), "at {}", self.text);
                let key = self.item();
                assert!(self.eat(": "), "at {}", self.text);
                entries.push((key, self.item()));
            }
            Value::Map(entries)
        } else if self.eat("[") {
            let mut items = Vec::new();
            while !self.eat("]") {
                assert!(items.is_empty() || self.eat(", "), "at {}", self.text);
                items.push(self.item());
            }
            Value::Array(items)
        } else if self.eat("\"") {
            Value::Text(self.until('"'))
        } else if self.eat("h'") {
            Value::Bytes(unhex(&self.until('\'')))
        } else {
            let digits = self.text.chars().take_while(char::is_ascii_digit).count();
            let n = self.text[..digits].parse().unwrap_or_else(|_| panic!("at {}", self.text));
            self.text = &self.text[digits..];
            Value::UInt(n)
        }
    }
}

/// The output of `v.op` on `v.input`, in the corpus's `expect` syntax.
fn run(v: &Vector) -> String {
    let result: Result<String, Refusal> = (|| match v.op.as_str() {
        "plan-id" => Ok(hex::encode(&plan_id(&decode_plan(&unhex(&v.input))?))),
        "intent-id" => Ok(hex::encode(&intent_id(&decode_intent(&unhex(&v.input))?))),
        "grant" => Ok(Grant::parse(&v.input)?.to_string()),
        "rel-path" => Ok(if is_canonical_rel_path(v.input.as_bytes()) {
            "ok".to_string()
        } else {
            format!("refuse:{}", RefusalReason::PathEscape)
        }),
        "required-grants" => {
            let bar = v.input.find('|').expect("required-grants input has a '|'");
            let op = decode_operation(&decode_record(&unhex(&v.input[..bar]))?)?;
            let grants = required_grants(&op, &v.input[bar + 1..])?;
            Ok(grants.iter().map(|g| g.to_string()).collect::<Vec<_>>().join(","))
        }
        "audit-digest" => Ok(hex::encode(&audit_record_digest(&decode_audit_record(
            &unhex(&v.input),
        )?))),
        "frame" => Ok(hex::encode(&frame(&unhex(&v.input))?)),
        "context-digest" => Ok(hex::encode(&context_digest(&unhex(&v.input)))),
        "request" | "response" | "event" => {
            Ok(hex::encode(&cbor::encode(&Notation::parse(&v.input))))
        }
        other => Ok(format!("unknown-op {other}")),
    })();
    result.unwrap_or_else(|e| format!("refuse:{}", e.reason))
}

#[test]
fn test_reproos_protocol_conformance_vectors() {
    let mut log = TestLog::new("test_reproos_protocol_conformance_vectors");
    let vectors = parse(CORPUS);
    log.line(format!("{} vectors", vectors.len()));
    assert!(
        vectors.len() >= MIN_VECTORS,
        "corpus truncated; {}",
        log.hint()
    );
    let mut mismatches = Vec::new();
    for v in &vectors {
        let got = run(v);
        log.line(format!(
            "{} [{}] expect={} got={}",
            v.name, v.op, v.expect, got
        ));
        if got != v.expect {
            mismatches.push(format!("{}: expected {} got {}", v.name, v.expect, got));
        }
    }
    for m in &mismatches {
        log.line(format!("MISMATCH {m}"));
    }
    assert!(
        mismatches.is_empty(),
        "{} of {} vectors mismatch; {}",
        mismatches.len(),
        vectors.len(),
        log.hint()
    );
}

#[test]
fn test_reproos_protocol_corpus_covers_every_operation_and_refusal() {
    let mut log = TestLog::new("test_reproos_protocol_corpus_covers_every_operation_and_refusal");
    let vectors = parse(CORPUS);
    for op in [
        "plan-id",
        "intent-id",
        "grant",
        "rel-path",
        "required-grants",
        "audit-digest",
        "frame",
        "context-digest",
        "request",
        "response",
        "event",
    ] {
        let n = vectors.iter().filter(|v| v.op == op).count();
        log.line(format!("{op}: {n}"));
        assert!(n > 0, "no vector for {op}; {}", log.hint());
    }
    for reason in [
        "malformed",
        "unsupported-family",
        "unknown-capability",
        "bad-scope",
        "bounds-exceeded",
        "path-escape",
    ] {
        let expect = format!("refuse:{reason}");
        assert!(
            vectors.iter().any(|v| v.expect == expect),
            "no vector expects {expect}; {}",
            log.hint()
        );
    }
}

/// The one session, plan and item the message vectors speak of.
const SESSION: &str = "s1-0011223344556677";
const PLAN: &str = "a955cd86b21902c968d5eaea10e08980067d612b1818d1be98af625737a45916";
const APPROVAL: &str = "00112233445566778899aabbccddeeff";

fn digest(hex_text: &str) -> [u8; 32] {
    unhex(hex_text).try_into().expect("32 bytes")
}

/// The request each provider request vector describes, built through the
/// client's own types, with its `requestId`.
fn provider_requests() -> Vec<(&'static str, ProviderRequest, Option<u64>)> {
    let execute = |approval: Option<&str>| ProviderRequest::Execute {
        plan_id: digest(PLAN),
        approval: approval.map(String::from),
    };
    vec![
        (
            "hello",
            ProviderRequest::Hello {
                families: vec![Family::Generation, Family::Checkout],
            },
            None,
        ),
        (
            "session.attach",
            ProviderRequest::Attach {
                session: SESSION.into(),
                secret: "5e".repeat(32),
            },
            None,
        ),
        (
            "context.fetch",
            ProviderRequest::Fetch {
                session: SESSION.into(),
                item: cited_item(),
            },
            None,
        ),
        ("plan.execute", execute(None), Some(7)),
        (
            "plan.execute of an approved stage",
            execute(Some(APPROVAL)),
            None,
        ),
        (
            "plan.execute of an approved activation",
            execute(Some(APPROVAL)),
            None,
        ),
        (
            "plan.cancel",
            ProviderRequest::Cancel {
                plan_id: digest(PLAN),
            },
            Some(8),
        ),
    ]
}

fn cited_item() -> ContextItemRef {
    ContextItemRef {
        item: digest("afbeb6411c45b8ec9e7a27422828b4948b9d4ffe03c1f95705be9e2797e8a2bc"),
        digest: context_digest(b"remember the milk\n"),
    }
}

fn captured() -> CapturedIntent {
    CapturedIntent {
        intent: digest("c00f39295f8bc35b073bebdfec9e80f9e165db2b2c935a98b54f7ac5c20d74f6"),
        text: "make the tab strip shorter".into(),
        context: Some(vec![
            ContextEntry {
                grant: Grant::parse("context.file:/home/u/notes.txt").unwrap(),
                item: Some(cited_item()),
            },
            ContextEntry {
                grant: Grant::parse("context.selection").unwrap(),
                item: None,
            },
        ]),
    }
}

/// Requests only the user's consent surface can send. The client has no way
/// to build them.
const CONSENT_REQUESTS: &[&str] = &[
    "session.create",
    "session.revoke",
    "grant.revoke",
    "context.capture",
    "intent.capture",
    "intent.feedback",
    "plan.show",
    "plan.approve",
    "plan.reject",
    "evidence.show",
];

/// The encoded bytes of the message vector `name`.
fn message(vectors: &[Vector], name: &str) -> Vec<u8> {
    let v = vectors
        .iter()
        .find(|v| v.name == name)
        .unwrap_or_else(|| panic!("the corpus has no {name:?}"));
    unhex(&v.expect)
}

/// The client writes every provider request as the corpus has it, and reads
/// the corpus's response to each.
#[test]
fn test_reproos_client_speaks_the_corpus_messages() {
    let mut log = TestLog::new("test_reproos_client_speaks_the_corpus_messages");
    let vectors = parse(CORPUS);
    let mut requests = provider_requests();
    // The plan is the corpus's own; its record is checked by `plan-id`.
    let submit = cbor::decode(&message(&vectors, "request plan.submit")).unwrap();
    let plan = decode_plan(&cbor::encode(submit.get("plan").unwrap())).unwrap();
    assert_eq!(plan_id(&plan), digest(PLAN), "{}", log.hint());
    requests.push(("plan.submit", ProviderRequest::SubmitPlan(plan), None));

    let covered: std::collections::BTreeSet<String> = requests
        .iter()
        .map(|(name, _, _)| *name)
        .chain(CONSENT_REQUESTS.iter().copied())
        .map(|name| format!("request {name}"))
        .collect();
    let in_corpus = vectors.iter().filter(|v| v.op == "request").map(|v| v.name.clone()).collect();
    assert_eq!(
        covered,
        in_corpus,
        "a request of the corpus is neither checked here nor the consent surface's; {}",
        log.hint()
    );

    let mut bodies = std::collections::BTreeMap::new();
    for (name, request, id) in requests {
        log.line(name);
        let bytes = id.map_or_else(|| request.encode(), |id| request.encode_with_id(id));
        assert_eq!(
            hex::encode(&bytes),
            hex::encode(&message(&vectors, &format!("request {name}"))),
            "{name}; {}",
            log.hint()
        );
        let response =
            decode_response(&request, &message(&vectors, &format!("response {name}"))).unwrap();
        assert_eq!(response.request_id, id, "{name}; {}", log.hint());
        bodies.insert(name, response.body);
        let refusal = decode_response(&request, &message(&vectors, "response refusal")).unwrap();
        assert_eq!((refusal.audit_seq, refusal.request_id), (23, Some(9)));
        let ResponseBody::Refused(e) = refusal.body else {
            panic!("{name}: not refused; {}", log.hint());
        };
        assert_eq!(e.reason, RefusalReason::UnknownTarget);
    }
    assert_eq!(
        bodies["hello"],
        ResponseBody::Hello {
            families: vec![Family::Checkout, Family::Generation]
        }
    );
    assert_eq!(
        bodies["session.attach"],
        ResponseBody::Attached {
            intents: Some(vec![captured()])
        }
    );
    assert_eq!(
        bodies["context.fetch"],
        ResponseBody::Fetched {
            bytes: b"remember the milk\n".to_vec()
        }
    );
    assert_eq!(
        bodies["plan.submit"],
        ResponseBody::Submitted {
            plan_id: digest(PLAN),
            approval_required: vec![2]
        }
    );
    assert_eq!(
        bodies["plan.cancel"],
        ResponseBody::Cancel {
            state: CancelState::Withdrawn
        }
    );
    let made = |name: &str| {
        let ResponseBody::Executed { results } = &bodies[name] else {
            panic!("{name}: {:?}", bodies[name]);
        };
        assert_eq!(results.len(), 1);
        let r = results[0].clone();
        (r.workspace, r.release, r.generation, r.previous)
    };
    let some = |s: &str| Some(s.to_string());
    assert_eq!(made("plan.execute"), (some("w2-aabbcc"), None, None, None));
    assert_eq!(
        made("plan.execute of an approved stage"),
        (None, some("r-1"), None, None)
    );
    assert_eq!(
        made("plan.execute of an approved activation"),
        (None, None, some("gen-2"), some("gen-1"))
    );
}

/// The client reads every event of the corpus.
#[test]
fn test_reproos_client_reads_the_corpus_events() {
    let mut log = TestLog::new("test_reproos_client_reads_the_corpus_events");
    let vectors = parse(CORPUS);
    let expected = [
        (
            "event plan.decided, approved",
            HostEvent::PlanDecided {
                plan: digest(PLAN),
                approval: Some(APPROVAL.into()),
            },
        ),
        (
            "event plan.decided, rejected",
            HostEvent::PlanDecided {
                plan: digest(PLAN),
                approval: None,
            },
        ),
        (
            "event intent.captured",
            HostEvent::IntentCaptured(captured()),
        ),
    ];
    assert_eq!(
        vectors.iter().filter(|v| v.op == "event").count(),
        expected.len(),
        "an event of the corpus is not covered here; {}",
        log.hint()
    );
    for (name, event) in expected {
        log.line(name);
        assert_eq!(
            decode_event(&message(&vectors, name)).unwrap(),
            event,
            "{name}; {}",
            log.hint()
        );
    }
}
