// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Canary test for FOBS-AREQ4 (specs/Fleet-Observability.md): no credential
//! reaches a log written through `ah_logging`, whatever the event carries.
//!
//! The test drives the real initialisation path (`init_with_writer` installs
//! the process-wide subscriber, so this file holds one test) and captures the
//! bytes the subscriber hands its writer — the bytes a log file would receive.
//! No mocks: the capture buffer stands in for the file only.

use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

use ah_logging::{Level, LogFormat, init_with_writer};
use tracing_subscriber::fmt::MakeWriter;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

struct CaptureGuard<'a>(MutexGuard<'a, Vec<u8>>);

impl Write for CaptureGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = CaptureGuard<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        CaptureGuard(self.0.lock().expect("capture lock"))
    }
}

#[test]
fn no_agent_harbor_token_reaches_the_log() {
    // The default filter must apply: an inherited `RUST_LOG=error` would
    // drop the WARN and INFO events and the test would see nothing. This
    // binary holds one test, so no other test reads the variable meanwhile.
    std::env::remove_var("RUST_LOG");
    let capture = Capture::default();
    init_with_writer(
        "ah-logging-canary",
        Level::INFO,
        LogFormat::Plaintext,
        capture.clone(),
    )
    .expect("install the subscriber");

    // The shapes an error text from another process can carry: a token in the
    // message, a token in a field, and one embedded in a hub's explanation.
    let device = "ahpx_canaryDEVICE0123456789";
    let service = "ahps_canary-SERVICE_0123";
    let remote_error = format!("hub refused: credential {service} is revoked");
    tracing::warn!(token_echo = %device, "the hub echoed {device}");
    tracing::warn!(error = %remote_error, "remote error");
    tracing::info!("this line carries no secret");

    let written = String::from_utf8(capture.0.lock().expect("capture lock").clone())
        .expect("log output is UTF-8");
    assert!(
        written.contains("this line carries no secret"),
        "the capture saw the events: {written}"
    );
    assert!(
        written.contains("hub refused: credential"),
        "the remote text is kept, only the token is scrubbed: {written}"
    );
    for leaked in ["ahpx_", "ahps_", "canaryDEVICE", "canary-SERVICE"] {
        assert!(
            !written.contains(leaked),
            "{leaked} reached the log: {written}"
        );
    }
}
