// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Env-gated, self-skipping **live capture** test.
//!
//! It is a no-op unless the operator points it at a real VNC endpoint, so it
//! never fails in CI or on machines without a hypervisor:
//!
//! - `AH_VM1_LIVE_VNC_URL=vnc://[:password@]host:port` — connect directly and
//!   capture one framebuffer.
//! - `AH_VM1_LIVE_TART_VM=<name>` (macOS only) — `tart run --vnc-experimental`
//!   the named VM, scrape its endpoint, then capture.
//!
//! With neither set the test prints a skip notice and returns success.
#![allow(clippy::disallowed_methods)] // env-gated test prints skip/diagnostic notices

use ah_vm_computer_use::{VncClient, VncUrl};

#[test]
fn live_capture_when_configured() {
    if let Ok(raw) = std::env::var("AH_VM1_LIVE_VNC_URL") {
        let url = VncUrl::parse(&raw).expect("AH_VM1_LIVE_VNC_URL must be a valid vnc:// URL");
        let mut client = VncClient::connect(&url).expect("connect + handshake to live VNC server");
        let si = client.server_init().expect("handshake populated ServerInit").clone();
        let fb = client.capture_framebuffer().expect("capture framebuffer");
        assert_eq!(fb.rgba.len(), si.width as usize * si.height as usize * 4);
        assert!(
            fb.width > 0 && fb.height > 0,
            "live framebuffer has zero area"
        );
        eprintln!(
            "live capture OK: {}x{} desktop {:?}, {} RGBA bytes",
            fb.width,
            fb.height,
            si.name,
            fb.rgba.len()
        );
        // Which of the advertised encodings (ZRLE, then Raw) the server chose.
        eprintln!("live capture encodings: {}", client.last_update_encodings());
        return;
    }

    #[cfg(target_os = "macos")]
    if let Ok(vm) = std::env::var("AH_VM1_LIVE_TART_VM") {
        use ah_vm_computer_use::tart;
        let mut tart_vnc = tart::run_vnc(&vm).expect("tart run --vnc-experimental");
        let capture = (|| {
            let mut client = VncClient::connect(&tart_vnc.url)?;
            let fb = client.capture_framebuffer()?;
            // Which of the advertised encodings (ZRLE, then Raw) the server chose.
            eprintln!("live capture encodings: {}", client.last_update_encodings());
            Ok::<_, ah_vm_computer_use::RfbError>(fb)
        })();
        // Always try to stop the VM we started, regardless of capture outcome.
        let _ = tart_vnc.child.kill();
        let _ = tart_vnc.child.wait();
        let fb = capture.expect("capture framebuffer from tart VM");
        assert!(fb.width > 0 && fb.height > 0);
        eprintln!("live tart capture OK: {}x{}", fb.width, fb.height);
        return;
    }

    eprintln!(
        "skipping live capture: set AH_VM1_LIVE_VNC_URL (any host) or \
         AH_VM1_LIVE_TART_VM (macOS) to run it"
    );
}
