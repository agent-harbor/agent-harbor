// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The operations of the control socket's `Dashboard` request (M11,
//! AUL-AREQ2): the per-user registry of TUI dashboards and the choice of the
//! primary one (`specs/Handling-AH-URL-Scheme.md` § "The primary dashboard").
//!
//! The SSZ envelope is [`crate::control_plane_wire::DashboardRequest`]; the
//! operation travels in it as JSON, as the desktop operations do.
//!
//! What the client does **not** say is part of the contract. The daemon
//! chooses the dashboard's id, takes its pid and uid from the connection's
//! kernel peer credentials and reads its start time from the process table,
//! so no client can register a process other than itself, or an id another
//! dashboard holds. Only the connection that registered a dashboard may renew
//! it or claim primary for it, and closing that connection removes it.

use serde::{Deserialize, Serialize};

/// Refused: the peer is not an attested, unsandboxed Agent Harbor client of
/// the daemon's user.
pub const CODE_NOT_AUTHORIZED: &str = "not-authorized";
/// Refused: the dashboard's process could not be identified in the process
/// table (or the platform has none the daemon can read).
pub const CODE_PROCESS_UNKNOWN: &str = "process-unknown";
/// Refused: no dashboard with that id is registered on this connection.
pub const CODE_NOT_REGISTERED: &str = "not-registered";
/// Refused: the dashboard is registered but its lease or process is gone.
pub const CODE_NOT_LIVE: &str = "not-live";
/// Refused: the operation does not decode.
pub const CODE_BAD_REQUEST: &str = "bad-request";
/// Refused: this daemon keeps no dashboard registry.
pub const CODE_UNCONFIGURED: &str = "unconfigured";

/// Whether a dashboard has a window on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DashboardSessionKind {
    /// It runs in a terminal on this machine's desktop.
    LocalGui,
    /// It runs over SSH or without a desktop: a link is delivered to it, but no
    /// window is focused.
    Remote,
}

/// One operation on the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum DashboardOp {
    /// Register the connecting process as a dashboard. The reply is a
    /// [`Registered`].
    Register { session_kind: DashboardSessionKind },
    /// Renew the lease of a dashboard this connection registered. A
    /// dashboard renews well inside [`LEASE_RENEW_INTERVAL_MS`].
    Renew { id: String },
    /// Make a dashboard this connection registered primary (`ah tui
    /// --primary`), until it exits or another dashboard claims.
    Claim { id: String },
    /// Which dashboard is primary. The reply is an `Option<PrimaryDashboard>`.
    Primary,
}

/// How often a dashboard renews its lease, in milliseconds: a third of the
/// ten-second lease, so two lost renewals do not end it.
pub const LEASE_RENEW_INTERVAL_MS: u64 = 3_000;

/// The reply to [`DashboardOp::Register`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registered {
    /// The id the daemon gave the dashboard.
    pub id: String,
    /// The text the dashboard puts in its terminal title (`ah:<id>`), so its
    /// window can be recognised by name.
    pub title_beacon: String,
}

/// The reply to [`DashboardOp::Primary`] when a dashboard is primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryDashboard {
    pub id: String,
    pub pid: u32,
    pub session_kind: DashboardSessionKind,
    pub title_beacon: String,
}

impl DashboardOp {
    /// The JSON the request's `op_json` carries.
    pub fn to_json(&self) -> Vec<u8> {
        // A value of this enum always encodes: it holds only strings.
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Decodes a request's `op_json`.
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_operations_have_a_stable_json_shape() {
        assert_eq!(
            String::from_utf8(
                DashboardOp::Register {
                    session_kind: DashboardSessionKind::LocalGui
                }
                .to_json()
            )
            .unwrap(),
            r#"{"op":"register","session_kind":"local-gui"}"#
        );
        assert_eq!(
            DashboardOp::from_json(br#"{"op":"claim","id":"d1"}"#).unwrap(),
            DashboardOp::Claim { id: "d1".into() }
        );
        assert_eq!(
            DashboardOp::from_json(br#"{"op":"primary"}"#).unwrap(),
            DashboardOp::Primary
        );
    }

    #[test]
    fn a_client_cannot_name_its_own_pid_or_id_at_registration() {
        // Unknown fields are ignored, never honoured: the pid and id come from
        // the daemon. Decoding succeeds and the fields are simply absent.
        let op = DashboardOp::from_json(
            br#"{"op":"register","session_kind":"remote","pid":1,"id":"other"}"#,
        )
        .unwrap();
        assert_eq!(
            op,
            DashboardOp::Register {
                session_kind: DashboardSessionKind::Remote
            }
        );
    }
}
