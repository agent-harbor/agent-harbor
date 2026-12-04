// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client attention report (UI-Broker M1a;
//! `specs/UI-Introspection-and-Steering-Broker.md` § Client Attention
//! Reports): what a running client tells the server about whether the user
//! is at it. The body of `PUT /api/v1/ui/clients/{client_id}`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Which kind of client reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttentionSurface {
    Webui,
    Gui,
    Tui,
    Pwa,
    Native,
    Background,
}

/// The report. It carries no document, path or title; the server refuses
/// unknown fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAttentionReport {
    /// A random id per install.
    pub device_id: String,
    pub device_label: Option<String>,
    pub surface: AttentionSurface,
    /// A front-end descriptor id (FES-M0): `ah-webui`, `ah-tui`, `ah-gui`, …
    pub front_end_id: String,
    pub visible: bool,
    pub focused: bool,
    /// `None` (`null`) where the client cannot tell, as ah-background sends
    /// when the OS cannot report the idle time.
    pub last_input_at: Option<DateTime<Utc>>,
    /// `None` where the client cannot tell.
    pub locked: Option<bool>,
    pub push_subscription_id: Option<String>,
}

/// The server's answer: how long the report holds and how often to resend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAttentionLease {
    pub lease_secs: u64,
    pub report_every_secs: u64,
}
