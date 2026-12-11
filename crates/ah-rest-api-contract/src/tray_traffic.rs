// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the Background Process marks its own requests as tray traffic.
//!
//! Normative text: Auto-Daemonization.md §_Activity and idle shutdown_ ("Tray
//! traffic"). The tray's activity stream, its feedback poll and the fleet
//! popup's reads (the balance snapshot and the fleet event stream, amended
//! 2026-12-07 by agent-upgrades for FBAL-M3; the offered remedies, FBAL-M4)
//! must not keep the per-user daemon
//! awake. The Background Process sends [`TRAY_CLIENT_HEADER`] with
//! [`TRAY_CLIENT_VALUE`] on exactly those read-only requests, and the REST
//! server's activity middleware honours the tag only for them (see
//! `ah_rest_server::request_activity::is_tray_traffic`). The names live here so
//! the sender and the receiver cannot drift apart.

/// The request header that marks tray traffic.
pub const TRAY_CLIENT_HEADER: &str = "x-ah-client";

/// The value of [`TRAY_CLIENT_HEADER`] the Background Process sends.
pub const TRAY_CLIENT_VALUE: &str = "tray";

/// The tray's activity stream (Server-Sent Events).
pub const TRAY_ACTIVITY_PATH: &str = "/api/v1/metrics/tokens";

/// The tray's feedback poll; the tag is honoured only with `channel=tray`.
pub const TRAY_FEEDBACK_PATH: &str = "/api/v1/feedback-deliveries";

/// The fleet popup's balance snapshot, with or without `?detail=`.
pub const TRAY_FLEET_BALANCE_PATH: &str = crate::fleet_balance::FLEET_BALANCE_PATH;

/// The fleet popup's stream (Server-Sent Events), carrying the `balance`
/// and `remedy` events.
pub const TRAY_FLEET_EVENTS_PATH: &str = crate::fleet_balance::FLEET_EVENTS_PATH;

/// The fleet popup's remedies list (`?status=offered`, the projection with
/// no prices; FBAL-M4). Only the list is tray traffic, not one record
/// (`/{id}`, which carries prices) or a dismissal.
pub const TRAY_FLEET_REMEDIES_PATH: &str = crate::fleet_remedies::FLEET_REMEDIES_PATH;
