// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The materializer side of the protocol: read one request, answer it.
//!
//! An adapter implements [`ProjectMaterializerAdapter`] and calls [`serve`]
//! from its `main`. The envelope rules are applied here, identically for
//! every adapter: the protocol version is checked first (an unknown one is
//! answered with `unsupported-protocol-version` and the versions spoken),
//! then the operation, then the request against the published schema; only a
//! valid request reaches the adapter.
//!
//! No error leaves with the user information of a URL it quotes (#664): what
//! a refusal quotes from the request (a value the schema or the parameter
//! types refused) or an adapter's error quotes (a repository URL) may embed a
//! credential, and every error response passes through
//! [`crate::redact::redact_userinfo`].

use crate::protocol::{
    DescribeParams, DescribeResult, ErrorCode, MaterializeParams, MaterializeResult, Operation,
    PROTOCOL_VERSION, Plan, PlanParams, ProtocolError, ResolveParams, ResolveResult, Response,
};
use crate::redact::redact_userinfo;
use crate::schema::{self, Definition, Direction};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::{Read, Write};

/// A materializer implementation.
pub trait ProjectMaterializerAdapter {
    /// `describe`.
    fn describe(
        &self,
        config: &Value,
        params: DescribeParams,
    ) -> Result<DescribeResult, ProtocolError>;
    /// `resolve`.
    fn resolve(
        &self,
        config: &Value,
        params: ResolveParams,
    ) -> Result<ResolveResult, ProtocolError>;
    /// `plan`.
    fn plan(&self, config: &Value, params: PlanParams) -> Result<Plan, ProtocolError>;
    /// `materialize`.
    fn materialize(
        &self,
        config: &Value,
        params: MaterializeParams,
    ) -> Result<MaterializeResult, ProtocolError>;
}

/// Answer one request document. Returns the response and whether it is a
/// success.
pub fn handle(adapter: &dyn ProjectMaterializerAdapter, request: &str) -> (Value, bool) {
    let document: Value = match serde_json::from_str(request.trim()) {
        Ok(document) => document,
        Err(error) => {
            return failure(
                None,
                ProtocolError::new(
                    ErrorCode::InvalidRequest,
                    format!("the request is not JSON: {error}"),
                ),
            );
        }
    };
    let operation = document.get("operation").and_then(Value::as_str).and_then(Operation::parse);
    match document.get("protocol_version") {
        Some(Value::Number(n)) if n.as_u64() == Some(u64::from(PROTOCOL_VERSION)) => {}
        Some(other) => return failure(operation, ProtocolError::unsupported_version(other)),
        None => return failure(operation, ProtocolError::unsupported_version(&Value::Null)),
    }
    let Some(operation) = operation else {
        return failure(
            None,
            ProtocolError::new(
                ErrorCode::UnknownOperation,
                format!(
                    "unknown operation {}",
                    document.get("operation").unwrap_or(&Value::Null)
                ),
            ),
        );
    };
    if let Err(errors) = schema::validate(
        Definition::Message(operation, Direction::Request),
        &document,
    ) {
        return failure(
            Some(operation),
            ProtocolError::new(ErrorCode::InvalidRequest, errors.join("; ")),
        );
    }
    let config = document.get("config").cloned().unwrap_or_else(|| serde_json::json!({}));
    let params = document.get("params").cloned().unwrap_or(Value::Null);
    match operation {
        Operation::Describe => dispatch(operation, params, |p| adapter.describe(&config, p)),
        Operation::Resolve => dispatch(operation, params, |p| adapter.resolve(&config, p)),
        Operation::Plan => dispatch(operation, params, |p| adapter.plan(&config, p)),
        Operation::Materialize => dispatch(operation, params, |p| adapter.materialize(&config, p)),
    }
}

fn dispatch<P: DeserializeOwned, R: Serialize>(
    operation: Operation,
    params: Value,
    run: impl FnOnce(P) -> Result<R, ProtocolError>,
) -> (Value, bool) {
    let params: P = match serde_json::from_value(params) {
        Ok(params) => params,
        Err(error) => {
            return failure(
                Some(operation),
                ProtocolError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid params: {error}"),
                ),
            );
        }
    };
    match run(params) {
        Ok(result) => (
            serde_json::to_value(Response::ok(operation, result)).expect("responses serialize"),
            true,
        ),
        Err(error) => failure(Some(operation), error),
    }
}

/// The error response for `error`. Every error response leaves through here,
/// so here its message loses the user information of every URL it quotes:
/// `invalid params: invalid type: string "https://user:token@host/repo", …`
/// becomes `… "https://host/repo", …`, and so do a schema violation that
/// quotes the refused value and an adapter's own error (#664).
fn failure(operation: Option<Operation>, mut error: ProtocolError) -> (Value, bool) {
    error.message = redact_userinfo(&error.message, &[]);
    (
        serde_json::to_value(Response::<Value>::error(operation, error))
            .expect("responses serialize"),
        false,
    )
}

/// Read one request from `input`, write the response to `output`, and return
/// the process exit code (0 on success, 1 on a protocol error, 2 when the
/// request could not be read or the response written).
pub fn serve(
    adapter: &dyn ProjectMaterializerAdapter,
    mut input: impl Read,
    mut output: impl Write,
) -> i32 {
    let mut request = String::new();
    if let Err(error) = input.read_to_string(&mut request) {
        let _ = writeln!(std::io::stderr(), "cannot read the request: {error}");
        return 2;
    }
    let (response, ok) = handle(adapter, &request);
    let written = serde_json::to_writer(&mut output, &response)
        .map_err(std::io::Error::other)
        .and_then(|()| output.write_all(b"\n"))
        .and_then(|()| output.flush());
    if let Err(error) = written {
        let _ = writeln!(std::io::stderr(), "cannot write the response: {error}");
        return 2;
    }
    if ok { 0 } else { 1 }
}

#[cfg(test)]
mod tests {
    //! # Mocks
    //!
    //! None: [`dispatch`] is given parameters its types refuse, so no adapter
    //! runs. The serve path as a whole is tested end to end in
    //! `tests/url_userinfo_redaction.rs`.

    use super::*;
    use serde_json::json;

    /// #664: the `invalid params` refusal quotes the value the parameter
    /// types refused, here a repository URL with user information where the
    /// source belongs. The response names the URL without it.
    #[test]
    fn invalid_params_never_echo_url_userinfo() {
        let (response, ok) = dispatch(
            Operation::Resolve,
            json!({ "source": "https://user:secret@host/repo", "cache_dir": "/cache" }),
            |_: ResolveParams| -> Result<ResolveResult, ProtocolError> {
                unreachable!("refused parameters never reach the adapter")
            },
        );
        assert!(
            !response.to_string().contains("secret"),
            "the refusal carries the URL's user information: {response}"
        );
        assert!(!ok);
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(message.starts_with("invalid params: "), "{response}");
        assert!(
            message.contains("\"https://host/repo\""),
            "the refusal names the URL: {response}"
        );
    }
}
