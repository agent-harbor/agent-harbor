// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol records, their canonical CBOR form and their identities
//! (spec §"Authority", §"Audit", §"Encoding and transport").
//!
//! The identity-bearing records (intent, plan, audit) accept no key outside
//! their schema, so one set of bytes has one meaning and one identity.

use crate::cbor::{self, Value};
use crate::error::{Refusal, RefusalReason};
use crate::grant::Grant;
use crate::vocab::{CapabilityKind, OpStatus, OperationKind};

pub const MAX_OPERATIONS_PER_PLAN: usize = 64;
pub const MAX_GRANTS_PER_SESSION: usize = 64;
pub const MAX_EVIDENCE_PER_PLAN: usize = 256;
pub const MAX_INTENT_TEXT_BYTES: usize = 16 * 1024;
pub const MAX_FRAME_BYTES: usize = 16 << 20;

pub const INTENT_CONTEXT: &str = "reproos.agent.intent.v1";
pub const PLAN_CONTEXT: &str = "reproos.agent.plan.v1";
pub const APPROVAL_CONTEXT: &str = "reproos.agent.approval.v1";
pub const AUDIT_CONTEXT: &str = "reproos.agent.audit.v1";
pub const RESULT_CONTEXT: &str = "reproos.agent.result.v1";
pub const CONTEXT_BYTES_CONTEXT: &str = "reproos.agent.context-bytes.v1";

/// A 32-byte BLAKE3 identity.
pub type Digest32 = [u8; 32];

/// `id(context, bytes) = BLAKE3-256(u32le(len(context)) ‖ context ‖ bytes)`,
/// the construction the Remix protocol also uses. Prefixing the context
/// with its length makes the context/input boundary unambiguous.
pub fn id(context: &str, bytes: &[u8]) -> Digest32 {
    let mut h = blake3::Hasher::new();
    h.update(&(context.len() as u32).to_le_bytes());
    h.update(context.as_bytes());
    h.update(bytes);
    *h.finalize().as_bytes()
}

/// A named operation argument. Values are bytes, so a source write carries
/// its content exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpArg {
    pub name: String,
    pub value: Vec<u8>,
}

/// One operation of a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub kind: OperationKind,
    /// A package name, a workspace id, a generation id or `active-app`.
    pub target: String,
    pub args: Vec<OpArg>,
}

impl Operation {
    pub fn new(kind: OperationKind, target: impl Into<String>) -> Self {
        Self {
            kind,
            target: target.into(),
            args: Vec::new(),
        }
    }

    /// Builder: add (or replace) argument `name`.
    pub fn with_arg(mut self, name: impl Into<String>, value: impl Into<Vec<u8>>) -> Self {
        let name = name.into();
        self.args.retain(|a| a.name != name);
        self.args.push(OpArg {
            name,
            value: value.into(),
        });
        self
    }

    /// The value of argument `name`, or empty when absent.
    pub fn arg(&self, name: &str) -> &[u8] {
        self.args
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.as_slice())
            .unwrap_or(&[])
    }

    pub fn has_arg(&self, name: &str) -> bool {
        self.args.iter().any(|a| a.name == name)
    }
}

/// A reference to content the consent surface captured (spec §"Context
/// items"): which item, and the digest of its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextItemRef {
    pub item: Digest32,
    pub digest: Digest32,
}

/// One context entry of an intent: the grant the context was captured
/// under and, exactly when that is a `context.file` grant, the item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEntry {
    pub grant: Grant,
    pub item: Option<ContextItemRef>,
}

/// A user request as the consent surface captured it. Providers decode
/// these; only the host creates them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub session_id: String,
    pub text: String,
    pub context_items: Vec<ContextEntry>,
    pub captured_at: u64,
}

/// The complete operation list a provider asks the host to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub session_id: String,
    pub intent_id: Digest32,
    pub base_generation: String,
    pub operations: Vec<Operation>,
    pub declared_capabilities: Vec<Grant>,
    pub evidence: Vec<Digest32>,
}

/// One audit log record (spec §"Audit").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditRecord {
    pub seq: u64,
    pub prev_digest: Digest32,
    pub time: u64,
    pub session_id: String,
    pub provider: String,
    pub family: String,
    pub kind: String,
    pub decision: String,
    pub reason: String,
    pub plan_id: String,
    pub intent_id: String,
    pub approval_id: String,
    pub grant: String,
    pub result_digest: String,
}

// ---------------------------------------------------------------------
// Field readers. Each refuses with `malformed` rather than panicking.

fn require_only_keys(v: &Value, allowed: &[&str]) -> Result<(), Refusal> {
    let Value::Map(entries) = v else {
        return Err(Refusal::malformed("expected a map"));
    };
    for (k, _) in entries {
        match k {
            Value::Text(t) if allowed.contains(&t.as_str()) => {}
            Value::Text(t) => return Err(Refusal::malformed(format!("unknown key {t:?}"))),
            _ => return Err(Refusal::malformed("map key is not text")),
        }
    }
    Ok(())
}

fn need<'a>(v: &'a Value, key: &str) -> Result<&'a Value, Refusal> {
    v.get(key).ok_or_else(|| Refusal::malformed(format!("missing key {key:?}")))
}

fn as_text(v: &Value, what: &str) -> Result<String, Refusal> {
    match v {
        Value::Text(t) => Ok(t.clone()),
        _ => Err(Refusal::malformed(format!("{what} is not text"))),
    }
}

fn as_bytes(v: &Value, what: &str) -> Result<Vec<u8>, Refusal> {
    match v {
        Value::Bytes(b) => Ok(b.clone()),
        _ => Err(Refusal::malformed(format!("{what} is not a byte string"))),
    }
}

fn as_uint(v: &Value, what: &str) -> Result<u64, Refusal> {
    match v {
        Value::UInt(n) => Ok(*n),
        _ => Err(Refusal::malformed(format!(
            "{what} is not an unsigned integer"
        ))),
    }
}

fn as_array<'a>(v: &'a Value, what: &str, max: usize) -> Result<&'a [Value], Refusal> {
    match v {
        Value::Array(items) if items.len() > max => Err(Refusal::new(
            RefusalReason::BoundsExceeded,
            format!("{what} has more than {max} entries"),
        )),
        Value::Array(items) => Ok(items),
        _ => Err(Refusal::malformed(format!("{what} is not an array"))),
    }
}

fn as_digest(v: &Value, what: &str) -> Result<Digest32, Refusal> {
    let b = as_bytes(v, what)?;
    b.try_into().map_err(|_| Refusal::malformed(format!("{what} is not 32 bytes")))
}

/// One deterministically encoded record; an oversized one refuses before
/// it is decoded.
pub fn decode_record(bytes: &[u8]) -> Result<Value, Refusal> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(Refusal::new(
            RefusalReason::BoundsExceeded,
            "record larger than a frame",
        ));
    }
    cbor::decode(bytes)
}

// ---------------------------------------------------------------------
// Grants, operations, intents and plans.

/// The text of a set of grants in the order a plan encodes it: ascending by
/// the bytes of the text, as context entries are, each once. `sorted_unique`
/// follows the vocabulary's order instead.
fn grant_texts(gs: &[Grant]) -> Vec<String> {
    let mut texts: Vec<String> = gs.iter().map(Grant::to_string).collect();
    texts.sort();
    texts.dedup();
    texts
}

fn grants_value(gs: &[Grant]) -> Value {
    Value::Array(grant_texts(gs).into_iter().map(Value::Text).collect())
}

fn decode_grants(v: &Value, what: &str, max: usize) -> Result<Vec<Grant>, Refusal> {
    let mut out = Vec::new();
    for e in as_array(v, what, max)? {
        out.push(Grant::parse(&as_text(e, "grant")?)?);
    }
    if !out.iter().map(Grant::to_string).eq(grant_texts(&out)) {
        return Err(Refusal::malformed(format!(
            "{what} is not sorted and unique"
        )));
    }
    Ok(out)
}

/// The digest of a captured item's bytes, which its context entry cites.
pub fn context_digest(bytes: &[u8]) -> Digest32 {
    id(CONTEXT_BYTES_CONTEXT, bytes)
}

fn context_value(entries: &[ContextEntry]) -> Value {
    let mut sorted: Vec<(String, &ContextEntry)> =
        entries.iter().map(|e| (e.grant.to_string(), e)).collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Array(
        sorted
            .into_iter()
            .map(|(grant, e)| {
                let mut fields = vec![("grant", Value::Text(grant))];
                if let Some(r) = &e.item {
                    fields.push(("item", Value::Bytes(r.item.to_vec())));
                    fields.push(("digest", Value::Bytes(r.digest.to_vec())));
                }
                Value::text_map(fields)
            })
            .collect(),
    )
}

/// Decode an array of context entries. They are in ascending order of the
/// bytes of their grants' text, one per grant.
pub fn decode_context(v: &Value) -> Result<Vec<ContextEntry>, Refusal> {
    let mut out = Vec::new();
    let mut previous: Option<String> = None;
    for e in as_array(v, "context", MAX_GRANTS_PER_SESSION)? {
        let text = as_text(need(e, "grant")?, "grant")?;
        let grant = Grant::parse(&text)?;
        let item = if grant.kind == CapabilityKind::ContextFile {
            require_only_keys(e, &["grant", "item", "digest"])?;
            Some(ContextItemRef {
                item: as_digest(need(e, "item")?, "context item")?,
                digest: as_digest(need(e, "digest")?, "context digest")?,
            })
        } else {
            require_only_keys(e, &["grant"])?;
            None
        };
        if previous.as_ref().is_some_and(|p| *p >= text) {
            return Err(Refusal::malformed("context is not sorted and unique"));
        }
        previous = Some(text);
        out.push(ContextEntry { grant, item });
    }
    Ok(out)
}

/// The CBOR map of an operation.
pub fn operation_value(op: &Operation) -> Value {
    Value::text_map([
        ("kind", Value::text(op.kind.as_str())),
        ("target", Value::text(op.target.clone())),
        (
            "args",
            Value::text_map(
                op.args.iter().map(|a| (a.name.clone(), Value::Bytes(a.value.clone()))),
            ),
        ),
    ])
}

pub fn decode_operation(v: &Value) -> Result<Operation, Refusal> {
    require_only_keys(v, &["kind", "target", "args"])?;
    let kind = OperationKind::parse_or(
        &as_text(need(v, "kind")?, "operation kind")?,
        RefusalReason::UnsupportedFamily,
    )?;
    let target = as_text(need(v, "target")?, "operation target")?;
    let Value::Map(entries) = need(v, "args")? else {
        return Err(Refusal::malformed("args is not a map"));
    };
    let mut args = Vec::with_capacity(entries.len());
    for (k, val) in entries {
        args.push(OpArg {
            name: as_text(k, "argument name")?,
            value: as_bytes(val, "argument value")?,
        });
    }
    // Deterministic decoding already rejected unsorted or duplicate keys;
    // keep the in-memory order equal to the canonical one.
    args.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Operation { kind, target, args })
}

/// Canonical bytes of an intent.
pub fn encode_intent(i: &Intent) -> Vec<u8> {
    cbor::encode(&Value::text_map([
        ("session", Value::text(i.session_id.clone())),
        ("text", Value::text(i.text.clone())),
        ("context", context_value(&i.context_items)),
        ("capturedAt", Value::UInt(i.captured_at)),
    ]))
}

/// `IntentId`. Intent text is hashed exactly as sent (no Unicode
/// normalization), so the consent surface fixes its form at capture.
pub fn intent_id(i: &Intent) -> Digest32 {
    id(INTENT_CONTEXT, &encode_intent(i))
}

pub fn decode_intent(bytes: &[u8]) -> Result<Intent, Refusal> {
    let v = decode_record(bytes)?;
    require_only_keys(&v, &["session", "text", "context", "capturedAt"])?;
    let session_id = as_text(need(&v, "session")?, "intent session")?;
    let text = as_text(need(&v, "text")?, "intent text")?;
    if text.len() > MAX_INTENT_TEXT_BYTES {
        return Err(Refusal::new(RefusalReason::BoundsExceeded, "intent text"));
    }
    let context_items = decode_context(need(&v, "context")?)?;
    let captured_at = as_uint(need(&v, "capturedAt")?, "capturedAt")?;
    Ok(Intent {
        session_id,
        text,
        context_items,
        captured_at,
    })
}

/// The CBOR map of a plan, as carried inside a `plan.submit` request.
pub fn plan_value(p: &Plan) -> Value {
    let mut evidence = p.evidence.clone();
    evidence.sort();
    evidence.dedup();
    Value::text_map([
        ("session", Value::text(p.session_id.clone())),
        ("intent", Value::Bytes(p.intent_id.to_vec())),
        ("base", Value::text(p.base_generation.clone())),
        (
            "operations",
            Value::Array(p.operations.iter().map(operation_value).collect()),
        ),
        ("capabilities", grants_value(&p.declared_capabilities)),
        (
            "evidence",
            Value::Array(evidence.iter().map(|d| Value::Bytes(d.to_vec())).collect()),
        ),
    ])
}

/// Canonical bytes of a plan.
pub fn encode_plan(p: &Plan) -> Vec<u8> {
    cbor::encode(&plan_value(p))
}

/// `PlanId`. Grants and evidence are sets, so their order does not change
/// it; operation order is meaningful and does.
pub fn plan_id(p: &Plan) -> Digest32 {
    id(PLAN_CONTEXT, &encode_plan(p))
}

pub fn decode_plan_value(v: &Value) -> Result<Plan, Refusal> {
    require_only_keys(
        v,
        &[
            "session",
            "intent",
            "base",
            "operations",
            "capabilities",
            "evidence",
        ],
    )?;
    let session_id = as_text(need(v, "session")?, "plan session")?;
    let intent_id = as_digest(need(v, "intent")?, "plan intent")?;
    let base_generation = as_text(need(v, "base")?, "plan base generation")?;
    let mut operations = Vec::new();
    for o in as_array(
        need(v, "operations")?,
        "operations",
        MAX_OPERATIONS_PER_PLAN,
    )? {
        operations.push(decode_operation(o)?);
    }
    let declared_capabilities = decode_grants(
        need(v, "capabilities")?,
        "capabilities",
        MAX_GRANTS_PER_SESSION,
    )?;
    let mut evidence = Vec::new();
    for e in as_array(need(v, "evidence")?, "evidence", MAX_EVIDENCE_PER_PLAN)? {
        evidence.push(as_digest(e, "evidence digest")?);
    }
    Ok(Plan {
        session_id,
        intent_id,
        base_generation,
        operations,
        declared_capabilities,
        evidence,
    })
}

pub fn decode_plan(bytes: &[u8]) -> Result<Plan, Refusal> {
    decode_plan_value(&decode_record(bytes)?)
}

/// The identity of one executed operation's result: which plan and which
/// operation produced it, and what it reported. A later plan cites results
/// by this identity in its `evidence`; the host refuses evidence that is not
/// a result of the same session (`evidence-unknown`).
pub fn result_id(
    plan_id: &Digest32,
    index: u64,
    kind: OperationKind,
    status: OpStatus,
    detail: &[u8],
    output: &[u8],
) -> Digest32 {
    id(
        RESULT_CONTEXT,
        &cbor::encode(&Value::text_map([
            ("plan", Value::Bytes(plan_id.to_vec())),
            ("index", Value::UInt(index)),
            ("kind", Value::text(kind.as_str())),
            ("status", Value::text(status.as_str())),
            ("detail", Value::Bytes(detail.to_vec())),
            ("output", Value::Bytes(output.to_vec())),
        ])),
    )
}

// ---------------------------------------------------------------------
// Audit records.

/// Canonical bytes of an audit record.
pub fn encode_audit_record(r: &AuditRecord) -> Vec<u8> {
    cbor::encode(&Value::text_map([
        ("seq", Value::UInt(r.seq)),
        ("prev", Value::Bytes(r.prev_digest.to_vec())),
        ("time", Value::UInt(r.time)),
        ("session", Value::text(r.session_id.clone())),
        ("provider", Value::text(r.provider.clone())),
        ("family", Value::text(r.family.clone())),
        ("kind", Value::text(r.kind.clone())),
        ("decision", Value::text(r.decision.clone())),
        ("reason", Value::text(r.reason.clone())),
        ("plan", Value::text(r.plan_id.clone())),
        ("intent", Value::text(r.intent_id.clone())),
        ("approval", Value::text(r.approval_id.clone())),
        ("grant", Value::text(r.grant.clone())),
        ("result", Value::text(r.result_digest.clone())),
    ]))
}

/// The digest the next record's `prev` names.
pub fn audit_record_digest(r: &AuditRecord) -> Digest32 {
    id(AUDIT_CONTEXT, &encode_audit_record(r))
}

pub fn decode_audit_record(bytes: &[u8]) -> Result<AuditRecord, Refusal> {
    let v = decode_record(bytes)?;
    require_only_keys(
        &v,
        &[
            "seq", "prev", "time", "session", "provider", "family", "kind", "decision", "reason",
            "plan", "intent", "approval", "grant", "result",
        ],
    )?;
    let t = |k: &str| -> Result<String, Refusal> { as_text(need(&v, k)?, k) };
    Ok(AuditRecord {
        seq: as_uint(need(&v, "seq")?, "audit seq")?,
        prev_digest: as_digest(need(&v, "prev")?, "audit prev")?,
        time: as_uint(need(&v, "time")?, "audit time")?,
        session_id: t("session")?,
        provider: t("provider")?,
        family: t("family")?,
        kind: t("kind")?,
        decision: t("decision")?,
        reason: t("reason")?,
        plan_id: t("plan")?,
        intent_id: t("intent")?,
        approval_id: t("approval")?,
        grant: t("grant")?,
        result_digest: t("result")?,
    })
}

/// Verify a sequence of audit records: the index of the first record that
/// breaks the chain, or `None` when it verifies.
pub fn verify_audit_chain(records: &[AuditRecord]) -> Option<usize> {
    let mut prev = [0u8; 32];
    for (i, r) in records.iter().enumerate() {
        if r.seq != i as u64 || r.prev_digest != prev {
            return Some(i);
        }
        prev = audit_record_digest(r);
    }
    None
}

// ---------------------------------------------------------------------
// Framing: a u32 big-endian length, then one CBOR item.

pub fn frame(payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(Refusal::new(
            RefusalReason::BoundsExceeded,
            "frame larger than 16 MiB",
        ));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}
