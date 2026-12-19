// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic **real-socket** integration test: a fake VNC server on a
//! loopback `TcpListener` speaks the canned RFB 3.8 script while a genuine
//! [`VncClient<TcpStream>`] connects, handshakes and captures a framebuffer.
//!
//! This exercises the exact `TcpStream` code path used in production (unlike
//! the in-memory unit tests) without any external hypervisor, so it runs in CI.

use ah_vm_computer_use::rfb::{self, PixelFormat};
use ah_vm_computer_use::{MouseButton, VncClient, VncUrl, input};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

/// A 2x1 image: red then blue, in the rgba_32 wire format (B,G,R,X).
fn server_script() -> Vec<u8> {
    let mut s = Vec::new();
    s.extend_from_slice(b"RFB 003.008\n");
    s.push(1); // one security type
    s.push(rfb::SECURITY_NONE);
    s.extend_from_slice(&0u32.to_be_bytes()); // SecurityResult OK
    s.extend_from_slice(&2u16.to_be_bytes()); // width
    s.extend_from_slice(&1u16.to_be_bytes()); // height
    PixelFormat::rgba_32().write(&mut s).unwrap();
    s.extend_from_slice(&3u32.to_be_bytes());
    s.extend_from_slice(b"vm1");
    // FramebufferUpdate: one Raw rect, 2x1
    s.push(0); // msg type
    s.push(0); // padding
    s.extend_from_slice(&1u16.to_be_bytes()); // rects
    s.extend_from_slice(&0u16.to_be_bytes()); // x
    s.extend_from_slice(&0u16.to_be_bytes()); // y
    s.extend_from_slice(&2u16.to_be_bytes()); // w
    s.extend_from_slice(&1u16.to_be_bytes()); // h
    s.extend_from_slice(&0i32.to_be_bytes()); // Raw
    s.extend_from_slice(&[0, 0, 255, 0]); // red   (B,G,R,X)
    s.extend_from_slice(&[255, 0, 0, 0]); // blue
    s
}

#[test]
fn tcp_loopback_handshake_and_capture() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.write_all(&server_script()).unwrap();
        sock.flush().unwrap();
        // Capture the client's outbound bytes until it closes the connection.
        let mut client_bytes = Vec::new();
        sock.read_to_end(&mut client_bytes).unwrap();
        client_bytes
    });

    let url = VncUrl::parse(&format!("vnc://{}:{}", addr.ip(), addr.port())).unwrap();
    // The fake server offers only security type None: the explicit opt-in is
    // what lets this (legitimate, local) session through.
    let mut client = VncClient::connect_with(&url, true).unwrap();

    let si = client.server_init().unwrap();
    assert_eq!((si.width, si.height), (2, 1));
    assert_eq!(si.name, "vm1");

    let fb = client.capture_framebuffer().unwrap();
    assert_eq!(fb.width, 2);
    assert_eq!(fb.height, 1);
    assert_eq!(
        fb.rgba,
        vec![
            255, 0, 0, 255, // red
            0, 0, 255, 255, // blue
        ]
    );

    // Drive the VM2 input verbs over the same real socket. Their exact bytes
    // must reach the server in order.
    client.click(3, 4).unwrap();
    client.type_text("Hi").unwrap();
    client.key("ctrl+c").unwrap();

    // Closing the socket lets the server's read_to_end return.
    drop(client);
    let client_bytes = server.join().unwrap();

    // The client must have sent its ProtocolVersion and a FramebufferUpdateRequest.
    assert!(client_bytes.starts_with(b"RFB 003.008\n"));
    let mut fbur = Vec::new();
    rfb::write_framebuffer_update_request(&mut fbur, false, 0, 0, 2, 1).unwrap();
    assert!(
        client_bytes.windows(fbur.len()).any(|w| w == fbur.as_slice()),
        "client never sent the expected FramebufferUpdateRequest"
    );

    // The input bytes must be the exact click → type → chord sequence, in order,
    // as a contiguous suffix of the client's output (nothing else follows).
    let mut expected_input = Vec::new();
    expected_input.extend_from_slice(&input::encode_all(&input::click_seq(
        3,
        4,
        MouseButton::Left,
    )));
    expected_input.extend_from_slice(&input::encode_all(&input::type_text("Hi").unwrap()));
    expected_input.extend_from_slice(&input::encode_all(&input::key_combo("ctrl+c").unwrap()));
    assert!(
        client_bytes.ends_with(&expected_input),
        "client did not send the expected input-injection byte sequence"
    );
}
