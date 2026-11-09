// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A finished span as Agent Harbor records it, and its OTLP encoding.
//!
//! The model is deliberately small — attributes, events, status — and is
//! converted to the OTLP protobuf messages
//! (<https://github.com/open-telemetry/opentelemetry-proto/blob/main/opentelemetry/proto/trace/v1/trace.proto>)
//! only inside the export worker, after the scrubber has run.

use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::common::v1::{AnyValue, ArrayValue, KeyValue, any_value};
use opentelemetry_proto::tonic::trace::v1 as proto;

use crate::trace_context::{SpanId, TraceContext, TraceId};

/// Nanoseconds since the Unix epoch, the unit of every OTLP timestamp.
pub fn now_unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// An attribute value (the subset of OTLP `AnyValue` Agent Harbor emits).
#[derive(Debug, Clone, PartialEq)]
pub enum AttributeValue {
    /// A string.
    String(String),
    /// A boolean.
    Bool(bool),
    /// A signed 64-bit integer.
    I64(i64),
    /// A double.
    F64(f64),
    /// An array of strings (e.g. `gen_ai.response.finish_reasons`).
    StringArray(Vec<String>),
}

impl From<&str> for AttributeValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_string())
    }
}
impl From<String> for AttributeValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}
impl From<bool> for AttributeValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<i64> for AttributeValue {
    fn from(value: i64) -> Self {
        Self::I64(value)
    }
}
impl From<u64> for AttributeValue {
    fn from(value: u64) -> Self {
        Self::I64(i64::try_from(value).unwrap_or(i64::MAX))
    }
}
impl From<f64> for AttributeValue {
    fn from(value: f64) -> Self {
        Self::F64(value)
    }
}
impl From<Vec<String>> for AttributeValue {
    fn from(value: Vec<String>) -> Self {
        Self::StringArray(value)
    }
}

/// One `key = value` attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    /// Attribute key (`gen_ai.request.model`, `ah.session_id`, …).
    pub key: String,
    /// Attribute value.
    pub value: AttributeValue,
}

/// A timestamped span event.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanEvent {
    /// Event name (e.g. `gen_ai.content.completion`).
    pub name: String,
    /// Event time.
    pub time_unix_nanos: u64,
    /// Event attributes.
    pub attributes: Vec<Attribute>,
}

/// OTLP `SpanKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanKind {
    /// An internal operation.
    Internal,
    /// An outgoing request (an LLM call).
    Client,
    /// An incoming request.
    Server,
}

/// OTLP span status.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SpanStatus {
    /// Not set.
    #[default]
    Unset,
    /// Explicitly OK.
    Ok,
    /// Failed, with a description (scrubbed like every other string).
    Error(String),
}

/// A span as recorded by an Agent Harbor component.
///
/// Built and filled by the caller, then handed to
/// [`crate::TelemetryEmitter::emit`], which scrubs it before it is queued.
#[derive(Debug, Clone, PartialEq)]
pub struct SpanRecord {
    /// Span name.
    pub name: String,
    /// Span kind.
    pub kind: SpanKind,
    /// Trace, span id, flags and `tracestate` of this span.
    pub context: TraceContext,
    /// Parent span id; `None` for a root span.
    pub parent_span_id: Option<SpanId>,
    /// Start time.
    pub start_unix_nanos: u64,
    /// End time (0 until [`Self::end`]).
    pub end_unix_nanos: u64,
    /// Attributes.
    pub attributes: Vec<Attribute>,
    /// Events.
    pub events: Vec<SpanEvent>,
    /// Status.
    pub status: SpanStatus,
}

impl SpanRecord {
    /// A new span with exactly `context` as its own context — for spans whose
    /// id was minted ahead of time (e.g. [`crate::SessionTraceIds`]).
    pub fn with_context(
        name: impl Into<String>,
        kind: SpanKind,
        context: TraceContext,
        parent_span_id: Option<SpanId>,
    ) -> Self {
        Self {
            name: name.into(),
            kind,
            context,
            parent_span_id,
            start_unix_nanos: now_unix_nanos(),
            end_unix_nanos: 0,
            attributes: Vec::new(),
            events: Vec::new(),
            status: SpanStatus::Unset,
        }
    }

    /// A new child of `parent` with a fresh span id.
    pub fn child_of(parent: &TraceContext, name: impl Into<String>, kind: SpanKind) -> Self {
        Self::with_context(name, kind, parent.child(), Some(parent.span_id))
    }

    /// A new root span in a fresh trace.
    pub fn root(name: impl Into<String>, kind: SpanKind) -> Self {
        Self::with_context(name, kind, TraceContext::new_root(), None)
    }

    /// The trace this span belongs to.
    pub fn trace_id(&self) -> TraceId {
        self.context.trace_id
    }

    /// Set (or replace) an attribute.
    pub fn set_attribute(&mut self, key: impl Into<String>, value: impl Into<AttributeValue>) {
        let key = key.into();
        let value = value.into();
        match self.attributes.iter_mut().find(|attr| attr.key == key) {
            Some(existing) => existing.value = value,
            None => self.attributes.push(Attribute { key, value }),
        }
    }

    /// The value of attribute `key`, when present.
    pub fn attribute(&self, key: &str) -> Option<&AttributeValue> {
        self.attributes.iter().find(|attr| attr.key == key).map(|attr| &attr.value)
    }

    /// Add an event stamped now.
    pub fn add_event(&mut self, name: impl Into<String>, attributes: Vec<Attribute>) {
        self.events.push(SpanEvent {
            name: name.into(),
            time_unix_nanos: now_unix_nanos(),
            attributes,
        });
    }

    /// Mark the span failed.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.status = SpanStatus::Error(message.into());
    }

    /// Stamp the end time (now), unless already ended.
    pub fn end(&mut self) {
        if self.end_unix_nanos == 0 {
            self.end_unix_nanos = now_unix_nanos().max(self.start_unix_nanos);
        }
    }

    /// Encode as an OTLP `Span`. An un-ended span is ended at encoding time.
    pub(crate) fn to_proto(&self) -> proto::Span {
        let end = if self.end_unix_nanos == 0 {
            now_unix_nanos().max(self.start_unix_nanos)
        } else {
            self.end_unix_nanos
        };
        proto::Span {
            trace_id: self.context.trace_id.to_bytes().to_vec(),
            span_id: self.context.span_id.to_bytes().to_vec(),
            trace_state: self.context.trace_state.clone().unwrap_or_default(),
            parent_span_id: self
                .parent_span_id
                .map(|id| id.to_bytes().to_vec())
                .unwrap_or_default(),
            flags: u32::from(self.context.flags),
            name: self.name.clone(),
            kind: match self.kind {
                SpanKind::Internal => proto::span::SpanKind::Internal,
                SpanKind::Client => proto::span::SpanKind::Client,
                SpanKind::Server => proto::span::SpanKind::Server,
            } as i32,
            start_time_unix_nano: self.start_unix_nanos,
            end_time_unix_nano: end,
            attributes: self.attributes.iter().map(Attribute::to_proto).collect(),
            events: self
                .events
                .iter()
                .map(|event| proto::span::Event {
                    time_unix_nano: event.time_unix_nanos,
                    name: event.name.clone(),
                    attributes: event.attributes.iter().map(Attribute::to_proto).collect(),
                    dropped_attributes_count: 0,
                })
                .collect(),
            status: match &self.status {
                SpanStatus::Unset => None,
                SpanStatus::Ok => Some(proto::Status {
                    message: String::new(),
                    code: proto::status::StatusCode::Ok as i32,
                }),
                SpanStatus::Error(message) => Some(proto::Status {
                    message: message.clone(),
                    code: proto::status::StatusCode::Error as i32,
                }),
            },
            ..Default::default()
        }
    }
}

impl Attribute {
    /// Build an attribute.
    pub fn new(key: impl Into<String>, value: impl Into<AttributeValue>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }

    pub(crate) fn to_proto(&self) -> KeyValue {
        KeyValue {
            key: self.key.clone(),
            value: Some(self.value.to_proto()),
            ..Default::default()
        }
    }
}

impl AttributeValue {
    pub(crate) fn to_proto(&self) -> AnyValue {
        let value = match self {
            AttributeValue::String(s) => any_value::Value::StringValue(s.clone()),
            AttributeValue::Bool(b) => any_value::Value::BoolValue(*b),
            AttributeValue::I64(i) => any_value::Value::IntValue(*i),
            AttributeValue::F64(f) => any_value::Value::DoubleValue(*f),
            AttributeValue::StringArray(items) => any_value::Value::ArrayValue(ArrayValue {
                values: items
                    .iter()
                    .map(|item| AnyValue {
                        value: Some(any_value::Value::StringValue(item.clone())),
                    })
                    .collect(),
            }),
        };
        AnyValue { value: Some(value) }
    }
}
