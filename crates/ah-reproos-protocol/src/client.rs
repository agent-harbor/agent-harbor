// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider's client for the integration host's `provider.sock` (on
//! Windows, its provider pipe).
//!
//! This is deliberately the *provider* side only. The protocol's consent
//! operations (session creation, intent capture, approval, rejection,
//! revocation) belong to the consent surface on a separate socket, and a
//! host refuses them on this one (spec I-AGT-3). This client therefore
//! offers no way to build them: an agent holding this API cannot even
//! express a self-approval.
//!
//! Messages are deterministic CBOR maps in length-prefixed frames
//! (spec §"Encoding and transport"). Besides the responses, the host sends
//! events on its own initiative (spec §"Messages": `plan.decided`,
//! `intent.captured`); an event carries `kind` and no `outcome`. The
//! client keeps the events it reads while waiting for a response, for
//! [`ProviderClient::next_event`], up to [`MAX_PENDING_EVENTS`].

use std::collections::VecDeque;
use std::io::{Read, Write};

use crate::cbor::{self, Value};
use crate::error::{Refusal, RefusalReason};
use crate::model::{self, ContextEntry, ContextItemRef, Digest32, MAX_FRAME_BYTES, Plan};
use crate::vocab::{Family, OpStatus};

/// The most events the client keeps unread. A host that sends more while
/// a response is outstanding, or before the provider takes them, gets
/// [`ClientError::EventBacklog`] instead of an unbounded buffer. The spec
/// sends events to the current attachment only and never queues them, so
/// a conforming host sends a handful per request.
pub const MAX_PENDING_EVENTS: usize = 1024;

/// The `protocol` value of `hello`.
pub const PROTOCOL_VERSION: u64 = 1;

/// Provider-side requests. There is intentionally no consent variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderRequest {
    /// Announce the families (all at major 1) this provider implements.
    Hello { families: Vec<Family> },
    /// Bind this connection to the session the consent surface created.
    Attach { session: String, secret: String },
    /// Read the contents of an item an intent of the session cites. The
    /// host authorizes and audits each fetch. Only the item's identity is
    /// sent; the response is refused as malformed unless its bytes match
    /// the digest the intent cites.
    Fetch {
        session: String,
        item: ContextItemRef,
    },
    /// Submit a plan; the host answers with its identity and which
    /// operations wait for the user's approval.
    SubmitPlan(Plan),
    /// Execute a submitted plan, naming the approval handle when one is
    /// required. The handle is opaque to the provider.
    Execute {
        plan_id: Digest32,
        approval: Option<String>,
    },
    /// Cancel a plan of this session: stop it if it is executing, withdraw
    /// it if it has not started. The host answers a cancellation as soon as
    /// it reads it, ahead of an outstanding `Execute` on the same
    /// connection, so send it with `ProviderClient::call_pipelined`.
    Cancel { plan_id: Digest32 },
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
            ProviderRequest::Fetch { session, item } => Value::text_map([
                ("kind", Value::text("context.fetch")),
                ("session", Value::text(session.clone())),
                ("item", Value::Bytes(item.item.to_vec())),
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
            ProviderRequest::Cancel { plan_id } => Value::text_map([
                ("kind", Value::text("plan.cancel")),
                ("plan", Value::Text(crate::hex::encode(plan_id))),
            ]),
        }
    }

    /// Canonical request bytes (without the frame header).
    pub fn encode(&self) -> Vec<u8> {
        cbor::encode(&self.to_value())
    }

    /// Canonical request bytes carrying `requestId`, which the host echoes
    /// in its response.
    pub fn encode_with_id(&self, request_id: u64) -> Vec<u8> {
        let Value::Map(mut entries) = self.to_value() else {
            unreachable!("requests are maps")
        };
        entries.push((Value::text("requestId"), Value::UInt(request_id)));
        cbor::encode(&Value::Map(entries))
    }
}

/// What a `plan.cancel` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelState {
    /// The plan was executing; its running operation stops and the rest of
    /// the plan does not run.
    Cancelling,
    /// The plan had not started; it is forgotten.
    Withdrawn,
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
    /// What the operation made, under its own key (spec §"Messages"): the
    /// workspace of `checkout.create`, `checkout.reapply` and
    /// `remix.compose`.
    pub workspace: Option<String>,
    /// The release `generation.stage` staged.
    pub release: Option<String>,
    /// The generation `generation.activate` or `generation.rollback`
    /// made active.
    pub generation: Option<String>,
    /// The generation it replaced.
    pub previous: Option<String>,
}

/// A user request the host captured for the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedIntent {
    pub intent: Digest32,
    pub text: String,
    /// What the user gave with the request; empty when they gave nothing.
    /// `None` when the host didn't say, as a host that predates context
    /// entries doesn't in its events: the request may have context the
    /// provider can't see.
    pub context: Option<Vec<ContextEntry>>,
}

/// A message the host sends on its own initiative, to the session's
/// current attachment only, never queued (spec §"Messages", events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    /// The user accepted or rejected, on the consent surface, a plan that
    /// needs an approval. `approval` is the handle to execute it with.
    PlanDecided {
        plan: Digest32,
        approval: Option<String>,
    },
    /// The consent surface captured a new intent for the session.
    IntentCaptured(CapturedIntent),
}

/// Whether a decoded frame from the host is an event: `kind`, no `outcome`.
fn is_event(v: &Value) -> bool {
    v.get("outcome").is_none() && v.get("kind").is_some()
}

fn digest_field(v: &Value, key: &str) -> Result<Digest32, Refusal> {
    match v.get(key) {
        Some(Value::Bytes(b)) => b
            .clone()
            .try_into()
            .map_err(|_| Refusal::malformed(format!("{key} is not 32 bytes"))),
        _ => Err(Refusal::malformed(format!("{key} is not a digest"))),
    }
}

fn captured_intent(v: &Value) -> Result<CapturedIntent, Refusal> {
    Ok(CapturedIntent {
        intent: digest_field(v, "intent")?,
        text: text_field(v, "text")?,
        context: v.get("context").map(model::decode_context).transpose()?,
    })
}

/// An intent of the `session.attach` list. Every host that sends the list
/// sends each intent's context with it.
fn listed_intent(v: &Value) -> Result<CapturedIntent, Refusal> {
    let intent = captured_intent(v)?;
    if intent.context.is_none() {
        return Err(Refusal::malformed("a listed intent has no context"));
    }
    Ok(intent)
}

/// Decode a host event.
pub fn decode_event(bytes: &[u8]) -> Result<HostEvent, Refusal> {
    let v = model::decode_record(bytes)?;
    if !is_event(&v) {
        return Err(Refusal::malformed("not an event"));
    }
    match text_field(&v, "kind")?.as_str() {
        "plan.decided" => {
            let plan = digest_field(&v, "plan")?;
            match text_field(&v, "decision")?.as_str() {
                "approved" => Ok(HostEvent::PlanDecided {
                    plan,
                    approval: Some(text_field(&v, "approval")?),
                }),
                "rejected" => Ok(HostEvent::PlanDecided {
                    plan,
                    approval: None,
                }),
                other => Err(Refusal::malformed(format!("unknown decision {other:?}"))),
            }
        }
        "intent.captured" => Ok(HostEvent::IntentCaptured(captured_intent(&v)?)),
        other => Err(Refusal::malformed(format!("unknown event {other:?}"))),
    }
}

fn optional_text(v: &Value, key: &str) -> Result<Option<String>, Refusal> {
    match v.get(key) {
        None => Ok(None),
        Some(Value::Text(t)) => Ok(Some(t.clone())),
        Some(_) => Err(Refusal::malformed(format!("result {key} is not text"))),
    }
}

/// A decoded host response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Sequence number of the audit record that decided this request.
    pub audit_seq: u64,
    /// The request's `requestId`, when it carried one.
    pub request_id: Option<u64>,
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseBody {
    /// `hello`: the families the host will serve.
    Hello { families: Vec<Family> },
    /// `session.attach`: the session's intents so far, oldest first. The
    /// host leaves out the oldest when the list would be too long. `None`
    /// when the host predates the list, which doesn't mean that the
    /// session has no intents.
    Attached {
        intents: Option<Vec<CapturedIntent>>,
    },
    /// `context.fetch`: the item's bytes, which match the cited digest.
    Fetched { bytes: Vec<u8> },
    /// `plan.submit`: the plan identity and the operation indices that
    /// need approval.
    Submitted {
        plan_id: Digest32,
        approval_required: Vec<u64>,
    },
    /// `plan.execute`: per-operation results.
    Executed { results: Vec<OpResult> },
    /// `plan.cancel`.
    Cancel { state: CancelState },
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
    let request_id = match v.get("requestId") {
        None => None,
        Some(Value::UInt(n)) => Some(*n),
        Some(_) => return Err(Refusal::malformed("response requestId is not an integer")),
    };
    if outcome == "refused" {
        let reason_text = text_field(&v, "reason")?;
        let reason = RefusalReason::parse(&reason_text)
            .ok_or_else(|| Refusal::malformed(format!("unknown refusal reason {reason_text:?}")))?;
        let detail = text_field(&v, "detail").unwrap_or_default();
        return Ok(Response {
            audit_seq,
            request_id,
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
                    workspace: optional_text(r, "workspace")?,
                    release: optional_text(r, "release")?,
                    generation: optional_text(r, "generation")?,
                    previous: optional_text(r, "previous")?,
                });
            }
            ResponseBody::Executed { results }
        }
        ProviderRequest::Cancel { .. } => {
            let state = match text_field(&v, "state")?.as_str() {
                "cancelling" => CancelState::Cancelling,
                "withdrawn" => CancelState::Withdrawn,
                other => {
                    return Err(Refusal::malformed(format!(
                        "unknown cancel state {other:?}"
                    )));
                }
            };
            ResponseBody::Cancel { state }
        }
        ProviderRequest::Attach { .. } => {
            let intents = match v.get("intents") {
                None => None,
                Some(Value::Array(items)) => {
                    Some(items.iter().map(listed_intent).collect::<Result<_, _>>()?)
                }
                Some(_) => return Err(Refusal::malformed("intents is not an array")),
            };
            ResponseBody::Attached { intents }
        }
        ProviderRequest::Fetch { item, .. } => {
            let Some(Value::Bytes(bytes)) = v.get("bytes") else {
                return Err(Refusal::malformed("fetch response has no bytes"));
            };
            let digest = digest_field(&v, "digest")?;
            if digest != item.digest || model::context_digest(bytes) != item.digest {
                return Err(Refusal::malformed(
                    "the fetched bytes are not the ones the intent cites",
                ));
            }
            ResponseBody::Fetched {
                bytes: bytes.clone(),
            }
        }
    };
    Ok(Response {
        audit_seq,
        request_id,
        body,
    })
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
    #[error("the host sent more than {limit} events that were not taken")]
    EventBacklog { limit: usize },
}

/// A connection to `provider.sock`. One response frame per request frame,
/// in request order, except that the host answers `plan.cancel` as soon as
/// it reads it (`call_pipelined`).
///
/// After a [`ClientError`] the connection must not be used again, because
/// responses to earlier requests may still be on it: connect and attach
/// anew. A host's refusal is a response, not such an error.
pub struct ProviderClient<S: Read + Write> {
    stream: S,
    /// Events read while waiting for a response, oldest first.
    events: VecDeque<HostEvent>,
}

impl<S: Read + Write> ProviderClient<S> {
    /// Wrap an already connected stream (any `Read + Write`, so tests and
    /// non-Unix transports can supply their own).
    pub fn from_stream(stream: S) -> Self {
        Self {
            stream,
            events: VecDeque::new(),
        }
    }

    /// Send `request` and decode the host's response.
    pub fn call(&mut self, request: &ProviderRequest) -> Result<Response, ClientError> {
        let framed = model::frame(&request.encode())?;
        self.stream.write_all(&framed)?;
        self.stream.flush()?;
        let bytes = self.next_response_frame()?;
        Ok(decode_response(request, &bytes)?)
    }

    /// The next frame that is not an event, keeping the events before it.
    fn next_response_frame(&mut self) -> Result<Vec<u8>, ClientError> {
        loop {
            let bytes = read_frame(&mut self.stream)?.ok_or(ClientError::Closed)?;
            if is_event(&model::decode_record(&bytes)?) {
                if self.events.len() >= MAX_PENDING_EVENTS {
                    return Err(ClientError::EventBacklog {
                        limit: MAX_PENDING_EVENTS,
                    });
                }
                self.events.push_back(decode_event(&bytes)?);
                continue;
            }
            return Ok(bytes);
        }
    }

    /// The next event: one already read, or the next frame, which must be
    /// an event (call it only with no request outstanding). Blocks until
    /// the host sends one or closes the connection.
    pub fn next_event(&mut self) -> Result<HostEvent, ClientError> {
        if let Some(e) = self.events.pop_front() {
            return Ok(e);
        }
        let bytes = read_frame(&mut self.stream)?.ok_or(ClientError::Closed)?;
        Ok(decode_event(&bytes)?)
    }

    /// The events read so far and not yet taken, oldest first.
    pub fn take_events(&mut self) -> Vec<HostEvent> {
        self.events.drain(..).collect()
    }

    /// Send every request without waiting, each with its index as
    /// `requestId`, then read one response per request and return them in
    /// REQUEST order, matched by `requestId` (the host may answer a
    /// cancellation before the execution it cancels).
    pub fn call_pipelined(
        &mut self,
        requests: &[ProviderRequest],
    ) -> Result<Vec<Response>, ClientError> {
        for (i, r) in requests.iter().enumerate() {
            let framed = model::frame(&r.encode_with_id(i as u64))?;
            self.stream.write_all(&framed)?;
        }
        self.stream.flush()?;
        let mut out: Vec<Option<Response>> = vec![None; requests.len()];
        for _ in 0..requests.len() {
            let bytes = self.next_response_frame()?;
            // Decode the id first: it says which request this answers.
            let id = match model::decode_record(&bytes)?.get("requestId") {
                Some(Value::UInt(n)) if (*n as usize) < requests.len() => *n as usize,
                _ => return Err(Refusal::malformed("response names no request of ours").into()),
            };
            if out[id].is_some() {
                return Err(Refusal::malformed("two responses to one request").into());
            }
            out[id] = Some(decode_response(&requests[id], &bytes)?);
        }
        Ok(out.into_iter().map(|r| r.expect("one response each")).collect())
    }
}

/// The stream a provider reaches the host over: a Unix domain socket, or
/// on Windows a named pipe (spec §"Encoding and transport" and §"The
/// Windows transport").
#[cfg(unix)]
pub type HostStream = std::os::unix::net::UnixStream;
/// The stream a provider reaches the host over: a Unix domain socket, or
/// on Windows a named pipe (spec §"Encoding and transport" and §"The
/// Windows transport").
#[cfg(windows)]
pub type HostStream = std::fs::File;

/// Connect to the host channel at `path`: the provider socket
/// (`$XDG_RUNTIME_DIR/reproos-agent/provider.sock` on ReproOS) or, on
/// Windows, the provider pipe (`\\.\pipe\reproos-agent-<SID>-<nonce>-provider`)
/// that `REPROOS_AGENT_SOCKET` names.
#[cfg(unix)]
pub fn connect_host(path: impl AsRef<std::path::Path>) -> std::io::Result<HostStream> {
    std::os::unix::net::UnixStream::connect(path)
}

/// `SECURITY_IDENTIFICATION`: the host may identify this client and can
/// never act as it (spec §"The Windows transport"; `CreateFileW`'s
/// `dwFlagsAndAttributes`, https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew).
#[cfg(windows)]
pub const SECURITY_IDENTIFICATION: u32 = 1 << 16;

/// How long [`connect_host`] waits for a free pipe instance.
#[cfg(windows)]
pub const PIPE_BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Connect to the host channel at `path`: the provider socket
/// (`$XDG_RUNTIME_DIR/reproos-agent/provider.sock` on ReproOS) or, on
/// Windows, the provider pipe (`\\.\pipe\reproos-agent-<SID>-<nonce>-provider`)
/// that `REPROOS_AGENT_SOCKET` names.
///
/// On Windows the pipe is opened at identification level
/// (`security_qos_flags` also sets `SECURITY_SQOS_PRESENT`), which is the
/// level the host requires. The host keeps an unconnected instance ready
/// after each connection, so `ERROR_PIPE_BUSY` is only the moment between
/// the two and is retried for at most [`PIPE_BUSY_WAIT`].
#[cfg(windows)]
pub fn connect_host(path: impl AsRef<std::path::Path>) -> std::io::Result<HostStream> {
    use std::os::windows::fs::OpenOptionsExt;
    /// winerror.h `ERROR_PIPE_BUSY`.
    const ERROR_PIPE_BUSY: i32 = 231;
    let deadline = std::time::Instant::now() + PIPE_BUSY_WAIT;
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(path.as_ref())
        {
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            other => return other,
        }
    }
}

impl ProviderClient<HostStream> {
    /// Connect to the host's provider channel (see [`connect_host`]).
    pub fn connect(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Ok(Self::from_stream(connect_host(path)?))
    }
}
