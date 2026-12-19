// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client against a hostile or impostor RFB server, over a **real loopback
//! socket**: a fake server on a `TcpListener` drives a genuine
//! `VncClient<TcpStream>`.
//!
//! - A server offering only security type None is refused unless the caller
//!   opted in (an impostor on the expected port gets no trusted session).
//! - Every server-supplied length (failure reasons, desktop name, framebuffer
//!   size) is capped: the client errors on the length alone, before allocating
//!   or reading the payload. The fake server sends the oversized length and then
//!   *nothing*, while the client socket has a read timeout: a client that tried
//!   to read the payload would block until the timeout, so returning promptly
//!   with [`RfbError::LengthLimit`] proves no payload read was attempted.
//!
//! Oversized lengths are 512 MiB, not ~4 GiB: a client without the cap
//! allocates the buffer (zeroed, so lazily mapped and never touched because no
//! payload arrives) before blocking, and 512 MiB keeps that safe on a shared host.

use ah_vm_computer_use::rfb::{self, MAX_FRAMEBUFFER_PIXELS, MAX_STRING_LEN, PixelFormat};
use ah_vm_computer_use::{RfbError, VncClient, VncUrl};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Oversized length the fake server sends (see module docs for why not 4 GiB).
const HUGE_LEN: u32 = 512 * 1024 * 1024;
/// Client read timeout: an uncapped client blocks this long on the payload.
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(5);
/// A capped client must fail well inside the read timeout.
const PROMPT: Duration = Duration::from_secs(2);
const PASSWORD: &[u8] = b"secret";

/// Run `script` as a one-connection fake server. `script` returns the client
/// bytes it consumed; afterwards the server keeps the connection open and drains
/// whatever else the client sends until it disconnects. Returns all client bytes.
fn spawn_server<F>(script: F) -> (SocketAddr, JoinHandle<Vec<u8>>)
where
    F: FnOnce(&mut TcpStream) -> Vec<u8> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
        let mut seen = script(&mut sock);
        let mut buf = [0u8; 4096];
        loop {
            match sock.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        seen
    });
    (addr, handle)
}

fn read_n(sock: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    sock.read_exact(&mut buf).unwrap();
    buf
}

fn server_init_bytes(width: u16, height: u16, name: &[u8]) -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(&width.to_be_bytes());
    s.extend_from_slice(&height.to_be_bytes());
    PixelFormat::rgba_32().write(&mut s).unwrap();
    s.extend_from_slice(&(name.len() as u32).to_be_bytes());
    s.extend_from_slice(name);
    s
}

/// Server side of ProtocolVersion + VNC-Auth (offering None *and* VNC-Auth),
/// checking the client's DES response. Returns the client bytes consumed.
fn serve_vnc_auth(sock: &mut TcpStream) -> Vec<u8> {
    sock.write_all(b"RFB 003.008\n").unwrap();
    let mut seen = read_n(sock, 12);
    sock.write_all(&[2, rfb::SECURITY_NONE, rfb::SECURITY_VNC_AUTH]).unwrap();
    let chosen = read_n(sock, 1);
    assert_eq!(
        chosen,
        [rfb::SECURITY_VNC_AUTH],
        "client must pick VNC-Auth"
    );
    seen.extend_from_slice(&chosen);
    let challenge: [u8; 16] = std::array::from_fn(|i| (i * 7) as u8);
    sock.write_all(&challenge).unwrap();
    let response = read_n(sock, 16);
    assert_eq!(response, rfb::vnc_auth_response(PASSWORD, &challenge));
    seen.extend_from_slice(&response);
    seen
}

fn client_stream(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(CLIENT_READ_TIMEOUT)).unwrap();
    s
}

/// Run a password handshake against `addr`; return the error and how long it took.
fn handshake_err(addr: SocketAddr, password: Option<&[u8]>) -> (RfbError, Duration) {
    let mut client = VncClient::new(client_stream(addr));
    let start = Instant::now();
    let err = client.handshake(password).expect_err("handshake must fail against this server");
    (err, start.elapsed())
}

fn assert_length_limit(
    err: &RfbError,
    elapsed: Duration,
    want_what: &str,
    want_len: u64,
    want_max: u64,
) {
    match err {
        RfbError::LengthLimit { what, len, max } => {
            assert_eq!(*what, want_what);
            assert_eq!((*len, *max), (want_len, want_max));
        }
        other => panic!("expected LengthLimit, got {other:?} after {elapsed:?}"),
    }
    let text = err.to_string();
    assert!(
        text.contains(&want_max.to_string()),
        "error must name the limit: {text}"
    );
    assert!(
        elapsed < PROMPT,
        "client took {elapsed:?}: it must reject on the length, not try to read the payload"
    );
}

// --- Security type None ------------------------------------------------------

// Falsifying mutation: initialise `allow_unauthenticated: true` in
// `VncClient::new` (client.rs), or in `rfb::select_security_type` return
// `Ok(SECURITY_NONE)` instead of `Err(UnauthenticatedRefused)` -> red.
#[test]
fn none_only_server_is_refused_by_default() {
    let (addr, server) = spawn_server(|sock| {
        sock.write_all(b"RFB 003.008\n").unwrap();
        let mut seen = read_n(sock, 12);
        sock.write_all(&[1, rfb::SECURITY_NONE]).unwrap();
        // A client that accepts None selects it here; finish the handshake for it
        // so such a client really ends up "connected".
        let mut chosen = [0u8; 1];
        if let Ok(1) = sock.read(&mut chosen) {
            seen.push(chosen[0]);
            sock.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
            sock.write_all(&server_init_bytes(1, 1, b"impostor")).unwrap();
        }
        seen
    });

    let url = VncUrl::parse(&format!("vnc://{}:{}", addr.ip(), addr.port())).unwrap();
    let err = VncClient::connect(&url)
        .err()
        .expect("default client must refuse a server that offers only None");
    match &err {
        RfbError::UnauthenticatedRefused(offered) => assert_eq!(offered, &[rfb::SECURITY_NONE]),
        other => panic!("expected UnauthenticatedRefused, got {other:?}"),
    }

    // The client sent its ProtocolVersion and nothing else: no None selection.
    assert_eq!(server.join().unwrap(), b"RFB 003.008\n");
}

// Control: the production shape (VNC-Auth, here offered alongside None) still
// completes the handshake with the default (no opt-in) client.
#[test]
fn vnc_auth_server_handshake_succeeds() {
    let (addr, server) = spawn_server(|sock| {
        let seen = serve_vnc_auth(sock);
        sock.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
        sock.write_all(&server_init_bytes(2, 1, b"tart")).unwrap();
        seen
    });

    let url = VncUrl::parse(&format!("vnc://:secret@{}:{}", addr.ip(), addr.port())).unwrap();
    let client = VncClient::connect(&url).expect("VNC-Auth handshake");
    let si = client.server_init().unwrap();
    assert_eq!((si.width, si.height, si.name.as_str()), (2, 1, "tart"));
    drop(client);

    let seen = server.join().unwrap();
    assert!(seen.starts_with(b"RFB 003.008\n"));
    assert_eq!(seen[12], rfb::SECURITY_VNC_AUTH);
}

// Control: a None-only server works when the caller explicitly opts in.
#[test]
fn none_only_server_accepted_with_explicit_opt_in() {
    let (addr, server) = spawn_server(|sock| {
        sock.write_all(b"RFB 003.008\n").unwrap();
        let mut seen = read_n(sock, 12);
        sock.write_all(&[1, rfb::SECURITY_NONE]).unwrap();
        seen.extend_from_slice(&read_n(sock, 1));
        sock.write_all(&0u32.to_be_bytes()).unwrap();
        sock.write_all(&server_init_bytes(1, 1, b"local")).unwrap();
        seen
    });

    let url = VncUrl::parse(&format!("vnc://{}:{}", addr.ip(), addr.port())).unwrap();
    let client = VncClient::connect_with(&url, true).expect("opted-in None handshake");
    assert_eq!(client.server_init().unwrap().name, "local");
    drop(client);
    assert_eq!(server.join().unwrap()[12], rfb::SECURITY_NONE);
}

// --- Server-supplied lengths ---------------------------------------------------

// Falsifying mutation: delete the `len > MAX_STRING_LEN` check in
// `rfb::read_string_u32` -> the client allocates 512 MiB and blocks reading the
// reason until the read timeout, failing with Io instead of LengthLimit.
#[test]
fn oversized_security_failure_reason_is_rejected_before_reading() {
    let (addr, server) = spawn_server(|sock| {
        sock.write_all(b"RFB 003.008\n").unwrap();
        let seen = read_n(sock, 12);
        sock.write_all(&[0]).unwrap(); // zero security types: failure + reason
        sock.write_all(&HUGE_LEN.to_be_bytes()).unwrap(); // ...and no payload
        seen
    });

    let (err, elapsed) = handshake_err(addr, None);
    assert_length_limit(
        &err,
        elapsed,
        "security-failure reason length",
        u64::from(HUGE_LEN),
        u64::from(MAX_STRING_LEN),
    );
    server.join().unwrap();
}

// Falsifying mutation: delete the `len > MAX_STRING_LEN` check in
// `rfb::read_string_u32` -> red (Io after the read timeout, not LengthLimit).
#[test]
fn oversized_desktop_name_is_rejected_before_reading() {
    let (addr, server) = spawn_server(|sock| {
        let seen = serve_vnc_auth(sock);
        sock.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
        // ServerInit with a huge name length and no name bytes.
        let mut si = server_init_bytes(1, 1, b"");
        let n = si.len();
        si[n - 4..].copy_from_slice(&HUGE_LEN.to_be_bytes());
        sock.write_all(&si).unwrap();
        seen
    });

    let (err, elapsed) = handshake_err(addr, Some(PASSWORD));
    assert_length_limit(
        &err,
        elapsed,
        "desktop-name length",
        u64::from(HUGE_LEN),
        u64::from(MAX_STRING_LEN),
    );
    server.join().unwrap();
}

// Falsifying mutation: in `rfb::read_security_result`, drop the
// `Err(e @ RfbError::LengthLimit { .. }) => return Err(e)` arm (fold it into
// the `Err(_) => String::new()` fallback) -> red (AuthFailed, not LengthLimit);
// removing the cap in `read_string_u32` instead also turns it red.
#[test]
fn oversized_auth_failure_reason_is_rejected_before_reading() {
    let (addr, server) = spawn_server(|sock| {
        let seen = serve_vnc_auth(sock);
        sock.write_all(&1u32.to_be_bytes()).unwrap(); // SecurityResult failed
        sock.write_all(&HUGE_LEN.to_be_bytes()).unwrap(); // reason length, no payload
        seen
    });

    let (err, elapsed) = handshake_err(addr, Some(PASSWORD));
    assert_length_limit(
        &err,
        elapsed,
        "auth-failure reason length",
        u64::from(HUGE_LEN),
        u64::from(MAX_STRING_LEN),
    );
    server.join().unwrap();
}

// Falsifying mutation: delete the `pixels > MAX_FRAMEBUFFER_PIXELS` check in
// `rfb::read_server_init` -> the client accepts a 65535x65535 desktop (a ~16 GiB
// framebuffer on the first capture) and blocks reading the rest of ServerInit.
#[test]
fn oversized_framebuffer_is_rejected() {
    let (addr, server) = spawn_server(|sock| {
        let seen = serve_vnc_auth(sock);
        sock.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
        // Only the ServerInit dimensions; nothing after them.
        sock.write_all(&u16::MAX.to_be_bytes()).unwrap();
        sock.write_all(&u16::MAX.to_be_bytes()).unwrap();
        seen
    });

    let (err, elapsed) = handshake_err(addr, Some(PASSWORD));
    assert_length_limit(
        &err,
        elapsed,
        "framebuffer pixel count",
        u64::from(u16::MAX) * u64::from(u16::MAX),
        MAX_FRAMEBUFFER_PIXELS,
    );
    server.join().unwrap();
}
