// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How the Background Process marks its own requests as tray traffic.
//!
//! Normative text: Auto-Daemonization.md §_Activity and idle shutdown_ ("Tray
//! traffic"). The tray's activity stream and its feedback poll must not keep
//! the per-user daemon awake. The Background Process sends [`TRAY_CLIENT_HEADER`]
//! with [`TRAY_CLIENT_VALUE`] on exactly those two read-only requests, and the
//! REST server's activity middleware honours the tag only for them (see
//! `ah_rest_server::request_activity::is_tray_traffic`). The names live here so
//! the sender and the receiver cannot drift apart.

/// The request header that marks tray traffic.
pub const TRAY_CLIENT_HEADER: &str = "x-ah-client";

/// The value of [`TRAY_CLIENT_HEADER`] the Background Process sends.
pub const TRAY_CLIENT_VALUE: &str = "tray";

/// The tray's activity stream (Server-Sent Events), the only stream that may
/// carry the tag.
pub const TRAY_ACTIVITY_PATH: &str = "/api/v1/metrics/tokens";

/// The tray's feedback poll; the tag is honoured only with `channel=tray`.
pub const TRAY_FEEDBACK_PATH: &str = "/api/v1/feedback-deliveries";
