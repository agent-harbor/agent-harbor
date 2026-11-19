// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relaying experimental plugin WebUI frames over the existing SSE/WS fan-out.
//!
//! A plugin's `panel/web/frame` is turned into a single Server-Sent Event whose
//! payload is keyed by `contributionId`, so the browser runtime can demux the
//! shared connection and route each frame to the right contribution box. The
//! heavy lifting lives in [`ah_plugin_protocol::relay`]; this module is the thin,
//! flag-gated seam inside `ah-rest-server`. Everything is gated behind
//! `experimental.plugins`: when the framework is disabled no plugin frame is ever
//! relayed to any client.
//!
//! See `specs/Plugin-Framework.md`.

use ah_plugin_protocol::messages::PanelWebFrameParams;
use ah_plugin_protocol::relay::{SseEvent, web_frame_to_sse};

/// Relay a plugin web frame onto the shared fan-out.
///
/// Returns `None` (relaying nothing) when the framework is disabled; otherwise
/// the SSE event to broadcast, demultiplexed by contribution id on the client.
pub fn relay_plugin_web_frame(enabled: bool, params: &PanelWebFrameParams) -> Option<SseEvent> {
    if !enabled {
        return None;
    }
    Some(web_frame_to_sse(params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::relay::{WEB_FRAME_EVENT, WebFramePayload};

    fn sample() -> PanelWebFrameParams {
        PanelWebFrameParams {
            contribution_id: "hello-panel:hello".to_string(),
            viewer: Some("fixed-viewer".to_string()),
            html: "<div class=\"hello-panel\"><h2>Hello, Panel!</h2><p>tick 0</p></div>"
                .to_string(),
            morph: Some("outer".to_string()),
            span: None,
            extra: Default::default(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn disabled_flag_relays_nothing() {
        assert!(relay_plugin_web_frame(false, &sample()).is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enabled_flag_relays_demuxable_sse_event() {
        let event: SseEvent = relay_plugin_web_frame(true, &sample()).expect("relayed");
        assert_eq!(event.event, WEB_FRAME_EVENT);
        let payload: WebFramePayload = serde_json::from_str(&event.data).unwrap();
        // Keyed by contribution id so the browser can route it to the right box.
        assert_eq!(payload.contribution_id, "hello-panel:hello");
        assert_eq!(payload.morph, "outer");
        assert!(payload.html.contains("Hello, Panel!"));
    }
}
