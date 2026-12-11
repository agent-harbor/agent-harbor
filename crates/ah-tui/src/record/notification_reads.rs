// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the recorder declares to the capture it records: the notification
//! frames an older recorder cannot decode that this one reads. Split out of
//! the recorder, which reaches it through `super`.

use std::env;
use std::path::{Path, PathBuf};

/// The declarations that this recorder reads the capture's frames that an
/// older recorder cannot decode, on its notification endpoints, for the
/// environment of the command it records: `LlmUsageTiming`
/// ([`ah_core::expected_events_client::NOTIFICATION_USAGE_TIMING_ENV`]),
/// `OverloadHold` (HD-AREQ6,
/// [`ah_core::expected_events_client::NOTIFICATION_OVERLOAD_HOLD_ENV`]) and
/// `RateLimitAbsorbedReason` (Session-Analytics M7 D2,
/// [`ah_core::expected_events_client::NOTIFICATION_HOLD_REASON_ENV`]).
/// Empty without an endpoint, and for a recorder nested in an enclosing
/// capture. The capture may be another build than the recorder, so it sends
/// each such frame only where a reader declared it: here
/// (`ExpectedEventsClient` folds the time into the call it precedes, for the
/// spending rate of LRC-AREQ2, and the reason into the absorbed episode it
/// precedes, which this recorder writes as the hold and its reason; the
/// overload notices become `ProxyOverloadHold` events). A nested recorder's
/// command runs no capture of its own (the enclosing one records its
/// traffic), and the enclosing recorder declared what it reads; a nested
/// recorder that reads the enclosing one's socket declares nothing for it.
/// An older nested recorder reading a newer enclosing recorder's socket
/// would still be sent the frames, which it cannot decode; that pairing is
/// not guarded
/// (issues/2026-11-11-an-older-nested-recorder-loses-its-captured-llm-requests-to-a-newer-enclosing-recorders-usage-timing-frames.org).
pub(super) fn notification_reads_declaration(
    socket: Option<&str>,
    sink: Option<&Path>,
    nested: bool,
) -> Vec<(String, String)> {
    if nested {
        return Vec::new();
    }
    let endpoints: Vec<PathBuf> = socket
        .map(PathBuf::from)
        .into_iter()
        .chain(sink.map(Path::to_path_buf))
        .collect();
    if endpoints.is_empty() {
        return Vec::new();
    }
    let Ok(declared) = env::join_paths(&endpoints) else {
        return Vec::new();
    };
    let declared = declared.to_string_lossy().into_owned();
    [
        ah_core::expected_events_client::NOTIFICATION_USAGE_TIMING_ENV,
        ah_core::expected_events_client::NOTIFICATION_OVERLOAD_HOLD_ENV,
        ah_core::expected_events_client::NOTIFICATION_HOLD_REASON_ENV,
        ah_core::expected_events_client::NOTIFICATION_LOGIN_REJECTED_ENV,
    ]
    .into_iter()
    .map(|name| (name.to_string(), declared.clone()))
    .collect()
}

/// What the recorder declares to the capture it records
/// ([`notification_reads_declaration`]); no mocks, the function alone.
#[cfg(test)]
mod tests {
    use super::*;

    /// Every declaration, naming the same endpoints.
    fn declared(endpoints: &str) -> Vec<(String, String)> {
        vec![
            (
                ah_core::expected_events_client::NOTIFICATION_USAGE_TIMING_ENV.to_string(),
                endpoints.to_string(),
            ),
            (
                ah_core::expected_events_client::NOTIFICATION_OVERLOAD_HOLD_ENV.to_string(),
                endpoints.to_string(),
            ),
            (
                ah_core::expected_events_client::NOTIFICATION_HOLD_REASON_ENV.to_string(),
                endpoints.to_string(),
            ),
            (
                ah_core::expected_events_client::NOTIFICATION_LOGIN_REJECTED_ENV.to_string(),
                endpoints.to_string(),
            ),
        ]
    }

    #[test]
    fn the_recorder_declares_the_endpoints_it_reads_and_a_nested_one_none() {
        let both = env::join_paths(["/run/notify/events.sock", "/run/notify/sink.sock"])
            .expect("a path list")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            notification_reads_declaration(
                Some("/run/notify/events.sock"),
                Some(Path::new("/run/notify/sink.sock")),
                false,
            ),
            declared(&both)
        );
        assert_eq!(
            notification_reads_declaration(None, Some(Path::new("/run/notify/sink.sock")), false),
            declared("/run/notify/sink.sock")
        );
        assert_eq!(
            notification_reads_declaration(None, None, false),
            Vec::new()
        );
        // A recorder nested in an enclosing capture reads that capture's
        // socket, which the enclosing recorder declared or not.
        assert_eq!(
            notification_reads_declaration(Some("/run/notify/events.sock"), None, true),
            Vec::new()
        );
    }
}
