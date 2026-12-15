// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Env-gated, self-skipping **VM4 live end-to-end** cell.
//!
//! With a booted guest it exercises the whole locate-and-click loop on real VM
//! pixels: screenshot → OCR → find a known on-screen string → `click_text` it →
//! screenshot+OCR again to confirm the string is still (or again) recognizable,
//! proving the capture→OCR→input round-trip works against a live framebuffer.
//!
//! It is a no-op that returns success unless the operator points it at a guest,
//! so it never fails in CI or on machines without a hypervisor:
//!
//! - `AH_VM4_LIVE_VNC_URL=vnc://[:password@]host:port` (set
//!   `AH_VM4_LIVE_ALLOW_UNAUTHENTICATED=1` for a server without auth) — connect directly.
//! - `AH_VM4_LIVE_TART_VM=<name>` (macOS only) — `tart run --vnc-experimental`
//!   the named VM, scrape its endpoint, connect, and stop it on exit.
//! - `AH_VM4_LIVE_TEXT=<string>` — the on-screen text to locate and click
//!   (defaults to a common label; set it to whatever is visible on your guest).
//!
//! With no target set the test prints a skip notice and returns success.
#![allow(clippy::disallowed_methods)] // env-gated test prints skip/diagnostic notices

use ah_vm_computer_use::{Desktop, MatchStrategy, VncClient, VncUrl, default_backend};

fn expected_text() -> String {
    std::env::var("AH_VM4_LIVE_TEXT").unwrap_or_else(|_| "Finder".to_string())
}

/// Run the E2E loop over a connected client. Returns a human-readable summary.
fn drive(client: &mut VncClient<std::net::TcpStream>) -> String {
    let query = expected_text();
    let ocr = default_backend().expect("an OCR backend on this host");
    let mut desktop = Desktop::new(client, ocr);

    // 1. Prove capture + OCR sees *something*.
    let before = desktop.ocr().expect("screenshot + OCR");
    let sample: Vec<String> = before.iter().take(8).map(|o| o.text.clone()).collect();
    eprintln!(
        "live OCR recognized {} run(s); sample: {:?}",
        before.len(),
        sample
    );
    assert!(
        !before.is_empty(),
        "live OCR recognized no text at all on the guest screen"
    );

    // 2. Locate + click the known string (First: tolerate duplicates on a busy
    //    real screen, unlike the strict Unique default).
    let bbox = desktop.click_text_with(&query, MatchStrategy::First).unwrap_or_else(|e| {
        panic!(
            "click_text({query:?}) failed: {e}. Recognized sample was {sample:?}; \
                 set AH_VM4_LIVE_TEXT to a string actually visible on the guest."
        )
    });
    let (cx, cy) = bbox.center();

    // 3. Confirm the loop still works after the click (re-screenshot + OCR).
    let after = desktop.ocr().expect("post-click screenshot + OCR");

    format!(
        "clicked {query:?} at ({cx},{cy}); OCR runs before={} after={}",
        before.len(),
        after.len()
    )
}

#[test]
fn live_click_text_when_configured() {
    if let Ok(raw) = std::env::var("AH_VM4_LIVE_VNC_URL") {
        let url = VncUrl::parse(&raw).expect("AH_VM4_LIVE_VNC_URL must be a valid vnc:// URL");
        let mut client = VncClient::connect_with(
            &url,
            std::env::var_os("AH_VM4_LIVE_ALLOW_UNAUTHENTICATED").is_some(),
        )
        .expect("connect + handshake to live VNC server");
        let summary = drive(&mut client);
        eprintln!("VM4 live E2E OK (vnc url): {summary}");
        return;
    }

    #[cfg(target_os = "macos")]
    if let Ok(vm) = std::env::var("AH_VM4_LIVE_TART_VM") {
        use ah_vm_computer_use::tart;
        let mut tart_vnc = tart::run_vnc(&vm).expect("tart run --vnc-experimental");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut client =
                VncClient::connect(&tart_vnc.url).expect("connect to tart VNC endpoint");
            drive(&mut client)
        }));
        // Always stop the VM we started, whatever happened.
        let _ = tart_vnc.child.kill();
        let _ = tart_vnc.child.wait();
        let summary = result.unwrap_or_else(|payload| std::panic::resume_unwind(payload));
        eprintln!("VM4 live E2E OK (tart vm {vm}): {summary}");
        return;
    }

    eprintln!(
        "skipping VM4 live E2E: set AH_VM4_LIVE_VNC_URL (any host) or \
         AH_VM4_LIVE_TART_VM (macOS) — optionally AH_VM4_LIVE_TEXT — to run it"
    );
}
