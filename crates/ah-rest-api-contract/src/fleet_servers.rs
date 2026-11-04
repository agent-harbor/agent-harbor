// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launching on a connected server from the workstation (Self-Hosted-Fleet
//! M14, `specs/Self-Hosted-Fleet.md` §3.8).
//!
//! A workstation's local daemon holds a connection to every
//! `[servers.<name>]` catalog entry (Federated-Remote-Daemon M1). Its REST API
//! — the one the local WebUI talks to — lists those servers
//! (`GET /api/v1/fleet/servers`) and each one's executors
//! (`GET /api/v1/fleet/servers/{name}/executors`, the server's own
//! `GET /api/v1/executors` read over the daemon's pooled connection), and a
//! task whose labels name one of them ([`TASK_SERVER_LABEL`]) is created on
//! that server through the same connection instead of on the workstation.
//! The executor and the required features of such a task are the server's
//! placement vocabulary (`agentHarbor.executorId`, `requires`; §3.4), carried
//! unchanged.

use serde::{Deserialize, Serialize};

/// The task label naming the connected server to create the task on: a
/// `[servers.<name>]` catalog name of the daemon that receives the request.
///
/// A label rather than a request field for the same reason the executor is
/// one (`agentHarbor.executorId`): it is a placement instruction for the
/// receiving server, and every client that can send labels can send it. The
/// daemon removes it before forwarding, so the server the task is created on
/// never sees it; a server that holds no connections refuses a task carrying
/// it rather than running the task itself.
pub const TASK_SERVER_LABEL: &str = "agentHarbor.server";

/// The task label naming the enrolled executor to place a task on.
///
/// With [`TASK_SERVER_LABEL`] it is also how a daemon reports a fleet
/// session's origin when it lists it (Self-Hosted-Fleet M15): a session of a
/// connected server is listed with both labels, the server's catalog name and
/// the executor it runs on.
pub const TASK_EXECUTOR_LABEL: &str = "agentHarbor.executorId";

/// One connected server of the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetServer {
    /// The `[servers.<name>]` catalog name; what a task names in
    /// [`TASK_SERVER_LABEL`].
    pub name: String,
    /// The server's base URL, without any userinfo.
    pub url: String,
    /// `connecting`, `online` or `offline`: whether a task can be created on
    /// it now.
    pub state: String,
}

/// `GET /api/v1/fleet/servers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FleetServersResponse {
    /// Every connected server, by name.
    pub servers: Vec<FleetServer>,
}

/// Where a session created through the daemon runs: the connected server it
/// was created on and the executor that server placed it on
/// (`CreateTaskResponse::origins`). The same origin the daemon's index of
/// remote sessions reports once the server's lifecycle feed lists the session
/// (Self-Hosted-Fleet M13).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SessionOrigin {
    /// The session's id on that server.
    pub session_id: String,
    /// The `[servers.<name>]` catalog name.
    pub server: String,
    /// The enrolled executor it runs on; `None` while the server has not
    /// placed it, or when it runs on the server itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_servers_serialize_in_camel_case() {
        let response = FleetServersResponse {
            servers: vec![FleetServer {
                name: "hub".into(),
                url: "http://127.0.0.1:1".into(),
                state: "online".into(),
            }],
        };
        let value = serde_json::to_value(&response).expect("serialize");
        assert_eq!(
            value,
            serde_json::json!({"servers": [{"name": "hub", "url": "http://127.0.0.1:1", "state": "online"}]})
        );
        let back: FleetServersResponse = serde_json::from_value(value).expect("decode");
        assert_eq!(back, response);
    }
}
