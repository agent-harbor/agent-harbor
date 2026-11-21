// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Harbor side of the wire form.
//!
//! [`WireBackend`] implements [`CacheBackend`] by sending each call as a
//! protocol request over a [`Transport`] and checking the response: its
//! protocol version (another one is refused as `unsupported-protocol-version`
//! naming the version found), the operation it answers, and the published
//! schema definition of that operation's response. Two transports exist: a
//! backend process ([`ProcessTransport`], one process per request, as the
//! materializer protocol does), and an in-process backend driven through the
//! same envelope handling the process would apply ([`InProcessTransport`]), so
//! the conformance suite exercises the wire form for every backend.

use crate::adapter;
use crate::backend::CacheBackend;
use crate::protocol::{
    Artifact, BackendDescription, BundleManifest, CombineParams, Compatibility, CompatibleParams,
    ContractOutcome, ContractParams, ErrorCode, ExportParams, ExportResult, ImportParams,
    ImportResult, InspectParams, Operation, PROTOCOL_VERSION, ProduceParams, ProtocolError,
    Request, Response,
};
use crate::schema;
use ah_process_output::ReliableWaitWithOutput;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

/// Carries one request document to a backend and its response back.
pub trait Transport {
    /// Send `request`; the response document, or why none came back.
    fn exchange(&self, request: &Value) -> Result<Value, String>;
}

/// An in-process backend, answered through [`adapter::handle_value`].
pub struct InProcessTransport<B: CacheBackend> {
    backend: B,
}

impl<B: CacheBackend> InProcessTransport<B> {
    /// Wrap `backend`.
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    /// The wrapped backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }
}

impl<B: CacheBackend> Transport for InProcessTransport<B> {
    fn exchange(&self, request: &Value) -> Result<Value, String> {
        Ok(adapter::handle_value(&self.backend, request).0)
    }
}

/// A backend process: `argv` is run once per request, the request is written
/// to its stdin and the response read from its stdout.
#[derive(Clone, Debug)]
pub struct ProcessTransport {
    argv: Vec<String>,
}

impl ProcessTransport {
    /// A transport running `argv` (program first).
    pub fn new(argv: Vec<String>) -> Result<Self, String> {
        if argv.is_empty() {
            return Err("a backend process needs a program".to_string());
        }
        Ok(Self { argv })
    }
}

impl Transport for ProcessTransport {
    fn exchange(&self, request: &Value) -> Result<Value, String> {
        let program = &self.argv[0];
        let mut child = Command::new(program)
            .args(&self.argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot start the backend {program}: {error}"))?;
        let body = serde_json::to_vec(request).map_err(|error| error.to_string())?;
        {
            // The backend reads its whole stdin before answering, so writing
            // first and closing cannot deadlock against its stdout.
            let mut stdin = child.stdin.take().ok_or("the backend's stdin is not a pipe")?;
            stdin
                .write_all(&body)
                .map_err(|error| format!("cannot write the request to {program}: {error}"))?;
        }
        let output = child
            .reliable_wait_with_output()
            .map_err(|error| format!("cannot read the backend {program}: {error}"))?;
        serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "the backend {program} ({}) did not answer with JSON: {error}; stderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })
    }
}

/// A [`CacheBackend`] reached through the wire form.
pub struct WireBackend<T: Transport> {
    transport: T,
}

impl<T: Transport> WireBackend<T> {
    /// A backend over `transport`.
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    /// The transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Send a raw request document and return the raw response, for the
    /// envelope checks of the conformance suite.
    pub fn exchange_raw(&self, request: &Value) -> Result<Value, String> {
        self.transport.exchange(request)
    }

    fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        operation: Operation,
        params: P,
    ) -> Result<R, ProtocolError> {
        let request = Request {
            protocol_version: PROTOCOL_VERSION,
            operation,
            params,
        };
        let request = serde_json::to_value(&request)
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidRequest, error.to_string()))?;
        let response = self
            .transport
            .exchange(&request)
            .map_err(|message| ProtocolError::new(ErrorCode::Internal, message))?;
        interpret(operation, &response)
    }
}

/// Check a response document and extract its result or error.
pub fn interpret<R: DeserializeOwned>(
    operation: Operation,
    response: &Value,
) -> Result<R, ProtocolError> {
    match response.get("protocol_version") {
        Some(Value::Number(n)) if n.as_u64() == Some(u64::from(PROTOCOL_VERSION)) => {}
        Some(other) => return Err(ProtocolError::unsupported_version(other)),
        None => return Err(ProtocolError::unsupported_version(&Value::Null)),
    }
    if let Err(errors) = schema::validate_response(operation, response) {
        return Err(ProtocolError::new(
            ErrorCode::Internal,
            format!(
                "the backend's {operation} response violates the protocol schema: {}",
                errors.join("; ")
            ),
        ));
    }
    let response: Response<R> = serde_json::from_value(response.clone()).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Internal,
            format!("the backend's {operation} response does not parse: {error}"),
        )
    })?;
    if let Some(error) = response.error {
        return Err(error);
    }
    if response.operation.as_deref() != Some(operation.as_str()) {
        return Err(ProtocolError::new(
            ErrorCode::Internal,
            format!(
                "the backend answered {:?} to a {operation} request",
                response.operation
            ),
        ));
    }
    response.result.ok_or_else(|| {
        ProtocolError::new(
            ErrorCode::Internal,
            format!("the backend's {operation} response has no result"),
        )
    })
}

impl<T: Transport> CacheBackend for WireBackend<T> {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        self.call(Operation::Describe, serde_json::json!({}))
    }
    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        self.call(Operation::Produce, params)
    }
    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        self.call(Operation::Combine, params)
    }
    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        self.call(Operation::Compatible, params)
    }
    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        self.call(Operation::Contract, params)
    }
    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        self.call(Operation::Export, params)
    }
    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        self.call(Operation::Import, params)
    }
    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        self.call(Operation::Inspect, params)
    }
}
