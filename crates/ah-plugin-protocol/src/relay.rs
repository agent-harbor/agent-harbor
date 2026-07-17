// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relaying a plugin's WebUI HTML frame over the existing SSE / WS fan-out.
//!
//! `ah-rest-server` already multiplexes a single SSE/WS connection to every
//! browser client. A plugin `panel/web/frame` is turned into one SSE event whose
//! payload is keyed by `contributionId`, so the browser runtime can **demux** the
//! stream and route each frame to the right contribution box. In X0 the frame is
//! static; the live morph is X1. Keeping this as a pure function lets the giant
//! `ah-rest-server` crate call it without embedding any plugin logic.

use crate::messages::PanelWebFrameParams;
use serde::{Deserialize, Serialize};

/// The SSE event name used for plugin web frames on the shared fan-out.
pub const WEB_FRAME_EVENT: &str = "plugin.panel.web.frame";

/// A single Server-Sent Event ready to be written to the shared fan-out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseEvent {
    /// The SSE `event:` field — clients subscribe/dispatch by this name.
    pub event: String,
    /// The SSE `data:` field — a JSON payload demuxed by `contributionId`.
    pub data: String,
}

/// The demux payload carried in the SSE `data:` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebFramePayload {
    /// The contribution whose box this frame targets (the demux key).
    pub contribution_id: String,
    /// The HTML fragment to morph into that box.
    pub html: String,
    /// How to morph: `outer` (default) or `inner`.
    pub morph: String,
}

/// Relay a `panel/web/frame` into an SSE event for the shared fan-out.
pub fn web_frame_to_sse(params: &PanelWebFrameParams) -> SseEvent {
    let payload = WebFramePayload {
        contribution_id: params.contribution_id.clone(),
        html: params.html.clone(),
        morph: params.morph.clone().unwrap_or_else(|| "outer".to_string()),
    };
    SseEvent {
        event: WEB_FRAME_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("web frame payload serializes"),
    }
}
