// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A loopback ICE server fixture for the `ah browser` e2e tests that prove a
//! page's WebRTC reaches no host the site modes or a site pack refuse
//! (`browser_site_modes.rs`, `browser_site_packs.rs`; the side channels of
//! `electron-app/src/main/browser-automation/side-channels.ts`).
//!
//! The fixture is one UDP socket (the page's STUN server and its TURN-over-UDP
//! server) and one TCP listener (its TURN-over-TCP server, and the target of
//! a `<link rel=preconnect>`), both on `127.0.0.1`. It answers nothing: it
//! only counts every datagram and every accepted connection, so a test can
//! assert that not one byte of the page's ICE gathering arrived. Chromium
//! sends a STUN binding request to every STUN server and a TURN allocate
//! request to every TURN server it is given as soon as the page sets a local
//! description (RFC 8445 §5.1.1, RFC 8656 §7), so an unconfined page
//! reaches both within a second.
//!
//! [`probe_js`] is the page-side half: a JavaScript expression (for
//! `browser.evaluate`) that opens a peer connection to the fixture in the
//! page's own realm and in the fresh realm of a new `about:blank` iframe (a
//! page script removing `RTCPeerConnection` from the page would not hold
//! there), adds a preconnect hint to the fixture's TCP port, first fetches
//! that port over HTTPS and HTTP (requests the gate refuses, which must issue
//! no tunnel ticket for it), waits for ICE gathering, and resolves to what
//! each realm gathered.

use std::net::{TcpListener, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

/// The loopback STUN/TURN fixture (module docs).
pub struct IceServerFixture {
    pub udp_port: u16,
    pub tcp_port: u16,
    datagrams: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
}

impl IceServerFixture {
    pub fn start() -> Self {
        let udp = UdpSocket::bind("127.0.0.1:0").expect("bind the STUN fixture");
        let udp_port = udp.local_addr().expect("udp address").port();
        let tcp = TcpListener::bind("127.0.0.1:0").expect("bind the TURN fixture");
        let tcp_port = tcp.local_addr().expect("tcp address").port();
        let datagrams = Arc::new(AtomicUsize::new(0));
        let connections = Arc::new(AtomicUsize::new(0));
        {
            let datagrams = datagrams.clone();
            udp.set_read_timeout(Some(Duration::from_millis(500))).expect("udp timeout");
            thread::spawn(move || {
                let mut buffer = [0u8; 2048];
                loop {
                    match udp.recv_from(&mut buffer) {
                        Ok(_) => {
                            datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => break,
                    }
                }
            });
        }
        {
            let connections = connections.clone();
            thread::spawn(move || {
                // Each accepted stream is dropped at once: counting it is
                // the point, and a closed TURN connection fails the page's
                // allocation rather than leaving it pending.
                for stream in tcp.incoming() {
                    if stream.is_ok() {
                        connections.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
        Self {
            udp_port,
            tcp_port,
            datagrams,
            connections,
        }
    }

    /// Datagrams the UDP socket received (STUN binding, TURN over UDP).
    pub fn datagrams(&self) -> usize {
        self.datagrams.load(Ordering::SeqCst)
    }

    /// Connections the TCP listener accepted (TURN over TCP, preconnect).
    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// The page-side probe (module docs): a JavaScript expression resolving to
/// `{ page: <gathered>, iframe: <gathered> }`, each the candidate types the
/// realm gathered (`"threw: …"` when the realm could not open a peer
/// connection at all). `host` names the ICE servers.
pub fn probe_js(fixture: &IceServerFixture, host: &str) -> String {
    let (udp, tcp) = (fixture.udp_port, fixture.tcp_port);
    format!(
        r#"(async () => {{
  const servers = [
    {{ urls: 'stun:{host}:{udp}' }},
    {{ urls: 'turn:{host}:{udp}?transport=udp', username: 'probe', credential: 'probe' }},
    {{ urls: 'turn:{host}:{tcp}?transport=tcp', username: 'probe', credential: 'probe' }},
  ];
  const link = document.createElement('link');
  link.rel = 'preconnect';
  link.href = 'http://{host}:{tcp}/';
  document.head.appendChild(link);
  // Requests the site modes or the pack refuse, to the very host and port of
  // the TURN-over-TCP server: a refused request must issue no tunnel ticket
  // the peer connection could then use. Each is expected to fail.
  for (const url of ['https://{host}:{tcp}/', 'http://{host}:{tcp}/']) {{
    try {{ await fetch(url, {{ mode: 'no-cors' }}); }} catch (_) {{}}
  }}
  const gather = async (realm) => {{
    try {{
      const pc = new realm.RTCPeerConnection({{ iceServers: servers }});
      const types = [];
      pc.onicecandidate = (event) => {{
        if (event.candidate) types.push(event.candidate.type + '/' + event.candidate.protocol);
      }};
      pc.createDataChannel('probe');
      await pc.setLocalDescription(await pc.createOffer());
      await new Promise((resolve) => {{
        const done = () => resolve();
        pc.onicegatheringstatechange = () => {{ if (pc.iceGatheringState === 'complete') done(); }};
        setTimeout(done, 6000);
      }});
      pc.close();
      return types;
    }} catch (error) {{
      return 'threw: ' + error;
    }}
  }};
  const frame = document.createElement('iframe');
  document.body.appendChild(frame);
  const [page, iframe] = await Promise.all([gather(window), gather(frame.contentWindow)]);
  // Late packets of the gathering have time to arrive before the test counts.
  await new Promise((resolve) => setTimeout(resolve, 1500));
  return {{ page, iframe }};
}})()"#
    )
}
