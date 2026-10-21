// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider's client for the integration host's `provider.sock`.
//!
//! This is deliberately the *provider* side only. The protocol's consent
//! operations (session creation, intent capture, approval, rejection,
//! revocation) belong to the consent surface on a separate socket, and a
//! host refuses them on this one (spec I-AGT-3). This client therefore
//! offers no way to build them: an agent holding this API cannot even
//! express a self-approval.
//!
//! Messages are deterministic CBOR maps in length-prefixed frames
//! (spec §"Encoding and transport").

use std::io::{Read, Write};

use crate::cbor::{self, Value};
use crate::error::{Refusal, RefusalReason};
use crate::model::{self, Digest32, MAX_FRAME_BYTES, Plan};
use crate::vocab::{Family, OpStatus};

/// The `protocol` value of `hello`.
pub const PROTOCOL_VERSION: u64 = 1;

/// Provider-side requests. There is intentionally no consent variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderRequest {
    /// Announce the families (all at major 1) this provider implements.
    Hello { families: Vec<Family> },
    /// Bind this connection to the session the consent surface created.
    Attach { session: String, secret: String },
    /// Submit a plan; the host answers with its identity and which
    /// operations wait for the user's approval.
    SubmitPlan(Plan),
    /// Execute a submitted plan, naming the approval handle when one is
    /// required. The handle is opaque to the provider.
    Execute {
        plan_id: Digest32,
        approval: Option<String>,
    },
}

impl ProviderRequest {
    /// The CBOR map of this request.
    pub fn to_value(&self) -> Value {
        match self {
            ProviderRequest::Hello { families } => {
                let mut fs = families.clone();
                fs.sort();
                fs.dedup();
                Value::text_map([
                    ("kind", Value::text("hello")),
                    ("protocol", Value::UInt(PROTOCOL_VERSION)),
                    (
                        "families",
                        Value::Array(
                            fs.iter().map(|f| Value::Text(format!("{}.v1", f.as_str()))).collect(),
                        ),
                    ),
                ])
            }
            ProviderRequest::Attach { session, secret } => Value::text_map([
                ("kind", Value::text("session.attach")),
                ("session", Value::text(session.clone())),
                ("secret", Value::text(secret.clone())),
            ]),
            ProviderRequest::SubmitPlan(plan) => Value::text_map([
                ("kind", Value::text("plan.submit")),
                ("plan", model::plan_value(plan)),
            ]),
            ProviderRequest::Execute { plan_id, approval } => {
                let mut entries = vec![
                    ("kind", Value::text("plan.execute")),
                    ("plan", Value::Text(crate::hex::encode(plan_id))),
                ];
                if let Some(a) = approval {
                    entries.push(("approval", Value::text(a.clone())));
                }
                Value::text_map(entries)
            }
        }
    }

    /// Canonical request bytes (without the frame header).
    pub fn encode(&self) -> Vec<u8> {
        cbor::encode(&self.to_value())
    }
}

/// The result of one executed operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpResult {
    pub status: OpStatus,
    pub detail: String,
    pub output: Vec<u8>,
    /// The host's identity of this result (`model::result_id`), which a
    /// later plan of the same session cites as `evidence`.
    pub result: Digest32,
}

/// A decoded host response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Sequence number of the audit record that decided this request.
    pub audit_seq: u64,
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseBody {
    /// `hello`: the families the host will serve.
    Hello { families: Vec<Family> },
    /// `plan.submit`: the plan identity and the operation indices that
    /// need approval.
    Submitted {
        plan_id: Digest32,
        approval_required: Vec<u64>,
    },
    /// `plan.execute`: per-operation results.
    Executed { results: Vec<OpResult> },
    /// Any other successful request.
    Ok,
    /// The host refused, with its reason code and detail.
    Refused(Refusal),
}

fn text_field(v: &Value, key: &str) -> Result<String, Refusal> {
    match v.get(key) {
        Some(Value::Text(t)) => Ok(t.clone()),
        _ => Err(Refusal::malformed(format!(
            "response field {key} is not text"
        ))),
    }
}

/// Decode a host response to `request`.
pub fn decode_response(request: &ProviderRequest, bytes: &[u8]) -> Result<Response, Refusal> {
    let v = model::decode_record(bytes)?;
    let outcome = text_field(&v, "outcome")?;
    let audit_seq = match v.get("auditSeq") {
        Some(Value::UInt(n)) => *n,
        _ => return Err(Refusal::malformed("response auditSeq is not an integer")),
    };
    if outcome == "refused" {
        let reason_text = text_field(&v, "reason")?;
        let reason = RefusalReason::parse(&reason_text)
            .ok_or_else(|| Refusal::malformed(format!("unknown refusal reason {reason_text:?}")))?;
        let detail = text_field(&v, "detail").unwrap_or_default();
        return Ok(Response {
            audit_seq,
            body: ResponseBody::Refused(Refusal::new(reason, detail)),
        });
    }
    if outcome != "ok" {
        return Err(Refusal::malformed(format!("unknown outcome {outcome:?}")));
    }
    let body = match request {
        ProviderRequest::Hello { .. } => {
            let Some(Value::Array(items)) = v.get("families") else {
                return Err(Refusal::malformed("hello response has no families"));
            };
            let mut families = Vec::new();
            for item in items {
                let Value::Text(t) = item else {
                    return Err(Refusal::malformed("family is not text"));
                };
                // A host never serves more than was announced; an entry
                // this client does not know is ignored, not trusted.
                if let Some(name) = t.strip_suffix(".v1") {
                    if let Ok(f) = Family::parse_or(name, RefusalReason::UnsupportedFamily) {
                        families.push(f);
                    }
                }
            }
            ResponseBody::Hello { families }
        }
        ProviderRequest::SubmitPlan(_) => {
            let plan_id: Digest32 = match v.get("plan") {
                Some(Value::Bytes(b)) => b
                    .clone()
                    .try_into()
                    .map_err(|_| Refusal::malformed("plan id is not 32 bytes"))?,
                _ => return Err(Refusal::malformed("submit response has no plan id")),
            };
            let Some(Value::Array(idx)) = v.get("approvalRequired") else {
                return Err(Refusal::malformed(
                    "submit response has no approvalRequired",
                ));
            };
            let mut approval_required = Vec::new();
            for i in idx {
                let Value::UInt(n) = i else {
                    return Err(Refusal::malformed("approval index is not an integer"));
                };
                approval_required.push(*n);
            }
            ResponseBody::Submitted {
                plan_id,
                approval_required,
            }
        }
        ProviderRequest::Execute { .. } => {
            let Some(Value::Array(items)) = v.get("results") else {
                return Err(Refusal::malformed("execute response has no results"));
            };
            let mut results = Vec::new();
            for r in items {
                let status =
                    OpStatus::parse_or(&text_field(r, "status")?, RefusalReason::Malformed)?;
                let output = match r.get("output") {
                    Some(Value::Bytes(b)) => b.clone(),
                    _ => return Err(Refusal::malformed("result output is not bytes")),
                };
                let result: Digest32 = match r.get("result") {
                    Some(Value::Bytes(b)) => b
                        .clone()
                        .try_into()
                        .map_err(|_| Refusal::malformed("result id is not 32 bytes"))?,
                    _ => return Err(Refusal::malformed("result has no result id")),
                };
                results.push(OpResult {
                    status,
                    detail: text_field(r, "detail")?,
                    output,
                    result,
                });
            }
            ResponseBody::Executed { results }
        }
        ProviderRequest::Attach { .. } => ResponseBody::Ok,
    };
    Ok(Response { audit_seq, body })
}

/// Read one frame from `r`; `Ok(None)` when the peer closed cleanly
/// between frames.
pub fn read_frame(r: &mut impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut head = [0u8; 4];
    match r.read_exact(&mut head) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let n = u32::from_be_bytes(head) as usize;
    if n > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame larger than 16 MiB",
        ));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    Ok(Some(body))
}

/// Errors of a client round trip: transport failures, or a response this
/// client cannot decode.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("transport: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(#[from] Refusal),
    #[error("the host closed the connection without a response")]
    Closed,
}

/// A connection to `provider.sock`. Requests are answered in order, one
/// response frame per request frame.
pub struct ProviderClient<S: Read + Write> {
    stream: S,
}

impl<S: Read + Write> ProviderClient<S> {
    /// Wrap an already connected stream (any `Read + Write`, so tests and
    /// non-Unix transports can supply their own).
    pub fn from_stream(stream: S) -> Self {
        Self { stream }
    }

    /// Send `request` and decode the host's response.
    pub fn call(&mut self, request: &ProviderRequest) -> Result<Response, ClientError> {
        let framed = model::frame(&request.encode())?;
        self.stream.write_all(&framed)?;
        self.stream.flush()?;
        let bytes = read_frame(&mut self.stream)?.ok_or(ClientError::Closed)?;
        Ok(decode_response(request, &bytes)?)
    }
}

#[cfg(unix)]
impl ProviderClient<std::os::unix::net::UnixStream> {
    /// Connect to the host's provider socket
    /// (`$XDG_RUNTIME_DIR/reproos-agent/provider.sock` on ReproOS).
    pub fn connect(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Ok(Self::from_stream(std::os::unix::net::UnixStream::connect(
            path,
        )?))
    }
}
