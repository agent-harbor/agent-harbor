// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! When a write tool runs: only as the execution of an approved proposal
//! (`specs/Department-SaaS-Connectors.md` § Finance connector handlers,
//! "Approved execution"; § Approval Proposals, "The stdio executor").
//!
//! The server lists its write tools in `write-gated` mode so the Connector
//! Tool Gateway can advertise and hold them, but a write reaching the server
//! is executed only when **both** of these hold:
//!
//! 1. the process was started by the server's approved-call executor
//!    (`ah extensions connector-call`), which alone sets [`APPROVED_CALL_ENV`]
//!    to the approved proposal's id. A session's launch never sets it: no
//!    manifest may declare it (Extension manifest validation refuses it as a
//!    server variable or a credential target), and the executor takes it from
//!    its own plan, not from the manifest;
//! 2. the call carries the same key as its idempotency key in
//!    `params._meta["agent-harbor.com/idempotency-key"]`
//!    ([`IDEMPOTENCY_META_KEY`]), as the executor's one `tools/call` does.
//!
//! and only for the first such call in the process: the executor sends one
//! call per process, so a second is refused. Anything else is the tool error
//! of a write that was not executed.
//!
//! The `quickbooks` connector serves its read tools the same way (operator
//! option 4: the session holds no QuickBooks credential, so every QuickBooks
//! call is an approved call; `connectors::quickbooks`), and the `cms-social`
//! connector its WordPress.com read (operator option 2: the session holds no
//! WordPress.com credential; `connectors::cms_social`).
//!
//! This is defense in depth, not the consent boundary: the gateway holds every
//! write a session sends. It protects only as far as the session's own
//! credential is narrower than the executor's write-scoped
//! `[[executor_credentials]]` (which only the executor's broker binds): a
//! process that set the variable itself reaches the provider with the
//! session's credential. QuickBooks' and WordPress.com's sessions have none,
//! so such a process reaches them with no grant at all; for the other
//! connectors it holds as far as their declared session scopes are read-only (`specs/Department-SaaS-Connectors.md` § Finance connector
//! handlers, "Approved execution").

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value};

use crate::connectors::support::check_idempotency_key;
use crate::handler::ToolError;

/// The environment variable the approved-call executor starts the server
/// with: the approved proposal's id. Also defined, and kept equal by a test,
/// in `ah_extensions::approved_call`, which this crate does not depend on.
pub const APPROVED_CALL_ENV: &str = "AH_CONNECTOR_APPROVED_CALL";

/// The `params._meta` key a `tools/call` carries its idempotency key under,
/// the proposal id (`ah_extensions::approved_call::IDEMPOTENCY_META_KEY`). MCP
/// reserves `_meta` for out-of-band request data
/// (<https://modelcontextprotocol.io/specification/2025-06-18/basic#meta>).
pub const IDEMPOTENCY_META_KEY: &str = "agent-harbor.com/idempotency-key";

/// The approved call a server process may execute: the key it was started
/// with, consumed by the first call that carries it.
#[derive(Debug)]
pub struct ApprovedCall {
    key: String,
    consumed: AtomicBool,
}

impl ApprovedCall {
    /// The approved call keyed `key` (a proposal id). Refused unless `key` has
    /// the form every write function requires of an idempotency key.
    pub fn new(key: impl Into<String>) -> Result<Self, ToolError> {
        let key = key.into();
        check_idempotency_key(&key)?;
        Ok(Self {
            key,
            consumed: AtomicBool::new(false),
        })
    }

    /// The approved call the environment names ([`APPROVED_CALL_ENV`]), if
    /// any; an empty value is none.
    pub fn from_env() -> Result<Option<Self>, ToolError> {
        match std::env::var(APPROVED_CALL_ENV) {
            Ok(key) if !key.is_empty() => Self::new(key).map(Some),
            Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(ToolError::InvalidArguments(format!(
                "{APPROVED_CALL_ENV} is not UTF-8"
            ))),
        }
    }

    /// The key it was started with.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The idempotency key the call with `params` executes under: this
    /// approved call's key when `params._meta` carries it and no call has
    /// claimed it yet, which it then does. `None` otherwise, including for a
    /// call carrying another key or none.
    pub fn claim(&self, params: &Map<String, Value>) -> Option<String> {
        let carried = params
            .get("_meta")
            .and_then(|meta| meta.get(IDEMPOTENCY_META_KEY))
            .and_then(Value::as_str)?;
        if carried != self.key {
            return None;
        }
        // Exactly once: of two calls carrying the key, the first claims it.
        if self.consumed.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(self.key.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn only_the_first_call_carrying_the_key_claims_it() {
        let approved = ApprovedCall::new("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B").unwrap();
        assert_eq!(approved.claim(&params(json!({"name": "x"}))), None);
        assert_eq!(
            approved.claim(&params(
                json!({"_meta": {IDEMPOTENCY_META_KEY: "prop_other"}})
            )),
            None
        );
        assert_eq!(
            approved.claim(&params(json!({"_meta": {IDEMPOTENCY_META_KEY: 7}}))),
            None
        );
        let carrying = params(json!({"_meta": {IDEMPOTENCY_META_KEY: approved.key()}}));
        assert_eq!(
            approved.claim(&carrying).as_deref(),
            Some("prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B")
        );
        assert_eq!(approved.claim(&carrying), None, "claimed once only");
    }

    #[test]
    fn a_malformed_key_is_refused() {
        for bad in ["", "prop:1", "a b", &"x".repeat(51)] {
            assert!(ApprovedCall::new(bad).is_err(), "{bad:?}");
        }
    }
}
