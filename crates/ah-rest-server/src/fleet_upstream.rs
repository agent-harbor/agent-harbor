// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's connected servers, as its REST API serves them to the local
//! WebUI (Self-Hosted-Fleet M14, `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! The REST server does not hold the connections itself: the workstation's
//! daemon runtime starts the connection pool after the REST state exists and
//! installs a [`FleetUpstream`] into the [`FleetUpstreamSlot`] the
//! configuration carries (the pattern of
//! `ServerConfig::account_limits_manual_refresh`). A server with nothing
//! installed — a hub, a test server — serves an empty server list, refuses
//! executor reads with `404`, and refuses a task whose labels name a server
//! (`ah_rest_api_contract::TASK_SERVER_LABEL`) with `400` rather than run it
//! itself while the caller believes it runs elsewhere.

use std::sync::{Arc, RwLock};

use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, ExecutorInventory, FleetServer, ProblemDetails,
};
use async_trait::async_trait;

use crate::error::ServerError;

/// Why the daemon could not do what was asked of a connected server.
#[derive(Debug, Clone, PartialEq)]
pub enum FleetUpstreamError {
    /// No `[servers.<name>]` entry of that name.
    UnknownServer(String),
    /// The server is not reachable now (offline, connecting, a transport
    /// failure); a retry may succeed.
    Unavailable {
        /// The catalog name.
        server: String,
        /// Credential-free reason.
        detail: String,
    },
    /// The server answered with an error; its problem document is relayed.
    Refused {
        /// The catalog name.
        server: String,
        /// The server's HTTP status.
        status: u16,
        /// The server's problem document.
        problem: Box<ProblemDetails>,
    },
}

impl From<FleetUpstreamError> for ServerError {
    fn from(error: FleetUpstreamError) -> Self {
        match error {
            FleetUpstreamError::UnknownServer(server) => ServerError::NotFound(format!(
                "no connected server named '{server}' (see `ah servers list`)"
            )),
            FleetUpstreamError::Unavailable { server, detail } => ServerError::ServiceUnavailable(
                format!("the connected server '{server}' is not reachable now: {detail}"),
            ),
            FleetUpstreamError::Refused {
                server,
                status,
                problem,
            } => ServerError::UpstreamRefused {
                server,
                status,
                problem,
            },
        }
    }
}

/// The daemon's connections to its `[servers.<name>]` entries, as the REST
/// API uses them.
#[async_trait]
pub trait FleetUpstream: Send + Sync {
    /// Every connected server, by name.
    fn servers(&self) -> Vec<FleetServer>;

    /// `server`'s executors: its `GET /api/v1/executors`, read over the
    /// daemon's connection with the catalog entry's credential.
    async fn executors(&self, server: &str) -> Result<ExecutorInventory, FleetUpstreamError>;

    /// Create `request` on `server` (its `POST /api/v1/tasks`), where its
    /// placement (an executor label, `requires`) is decided.
    async fn create_task(
        &self,
        server: &str,
        request: &CreateTaskRequest,
    ) -> Result<CreateTaskResponse, FleetUpstreamError>;
}

/// Where the daemon installs its [`FleetUpstream`]; empty by default. Cloning
/// shares it.
#[derive(Clone, Default)]
pub struct FleetUpstreamSlot {
    inner: Arc<RwLock<Option<Arc<dyn FleetUpstream>>>>,
}

impl std::fmt::Debug for FleetUpstreamSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FleetUpstreamSlot")
            .field("installed", &self.get().is_some())
            .finish()
    }
}

impl FleetUpstreamSlot {
    /// Install `upstream`, replacing any installed one.
    pub fn install(&self, upstream: Arc<dyn FleetUpstream>) {
        *self.inner.write().unwrap_or_else(|poison| poison.into_inner()) = Some(upstream);
    }

    /// Remove the installed upstream (at shutdown).
    pub fn uninstall(&self) {
        *self.inner.write().unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    /// The installed upstream, if any.
    pub fn get(&self) -> Option<Arc<dyn FleetUpstream>> {
        self.inner.read().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

/// The connected server `labels` names ([`ah_rest_api_contract::TASK_SERVER_LABEL`]),
/// trimmed; `None` when absent or blank.
#[must_use]
pub fn requested_server(labels: &std::collections::HashMap<String, String>) -> Option<&str> {
    labels
        .get(ah_rest_api_contract::TASK_SERVER_LABEL)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_label_is_read_trimmed_and_blank_is_none() {
        let mut labels = std::collections::HashMap::new();
        assert_eq!(requested_server(&labels), None);
        labels.insert(
            ah_rest_api_contract::TASK_SERVER_LABEL.to_string(),
            "  ".into(),
        );
        assert_eq!(requested_server(&labels), None);
        labels.insert(
            ah_rest_api_contract::TASK_SERVER_LABEL.to_string(),
            " hub ".into(),
        );
        assert_eq!(requested_server(&labels), Some("hub"));
    }

    #[test]
    fn an_empty_slot_holds_nothing_until_installed() {
        struct Nothing;
        #[async_trait]
        impl FleetUpstream for Nothing {
            fn servers(&self) -> Vec<FleetServer> {
                Vec::new()
            }
            async fn executors(
                &self,
                server: &str,
            ) -> Result<ExecutorInventory, FleetUpstreamError> {
                Err(FleetUpstreamError::UnknownServer(server.to_string()))
            }
            async fn create_task(
                &self,
                server: &str,
                _request: &CreateTaskRequest,
            ) -> Result<CreateTaskResponse, FleetUpstreamError> {
                Err(FleetUpstreamError::UnknownServer(server.to_string()))
            }
        }
        let slot = FleetUpstreamSlot::default();
        assert!(slot.get().is_none());
        let shared = slot.clone();
        shared.install(Arc::new(Nothing));
        assert!(slot.get().is_some(), "clones share the slot");
        slot.uninstall();
        assert!(shared.get().is_none());
    }
}
