// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`VncClient`] — sequences the [`crate::rfb`] codec over any duplex stream.
//!
//! The client is generic over `S: Read + Write`, so the exact same code path
//! drives a live [`std::net::TcpStream`] in production, a loopback socket in the
//! integration tests, and an in-memory duplex mock in the unit tests.

use crate::error::{Result, RfbError};
use crate::input::{self, InputEvent, MouseButton};
use crate::rfb::{self, Encoding, Framebuffer, PixelFormat, SECURITY_VNC_AUTH, ServerInit};
use crate::url::VncUrl;
use std::io::{Read, Write};
use std::net::TcpStream;

/// A connected RFB/VNC client over the duplex stream `S`.
///
/// Construct with [`VncClient::new`] (any stream) or [`VncClient::connect`]
/// (TCP from a `vnc://` URL), then call [`VncClient::handshake`] once and
/// [`VncClient::capture_framebuffer`] as many times as needed.
///
/// The client refuses RFB security type None (no authentication) unless the
/// caller opts in with [`VncClient::allow_unauthenticated`] /
/// [`VncClient::connect_with`]; the production target (Tart VNC) uses VNC-Auth.
pub struct VncClient<S: Read + Write> {
    stream: S,
    /// Accept security type None. Off by default.
    allow_unauthenticated: bool,
    /// The pixel format we asked the server to encode pixels in (rgba_32).
    pixel_format: PixelFormat,
    /// Populated by [`handshake`](Self::handshake).
    server_init: Option<ServerInit>,
}

impl<S: Read + Write> VncClient<S> {
    /// Wrap an already-connected duplex stream.
    pub fn new(stream: S) -> Self {
        VncClient {
            stream,
            allow_unauthenticated: false,
            pixel_format: PixelFormat::rgba_32(),
            server_init: None,
        }
    }

    /// Opt in (or out) of accepting a server that offers only security type
    /// None. Off by default: an unauthenticated server is refused with
    /// [`RfbError::UnauthenticatedRefused`].
    pub fn allow_unauthenticated(mut self, allow: bool) -> Self {
        self.allow_unauthenticated = allow;
        self
    }

    /// The `ServerInit` learned during the handshake, if it has run.
    pub fn server_init(&self) -> Option<&ServerInit> {
        self.server_init.as_ref()
    }

    /// Run the full RFB 3.8 handshake: ProtocolVersion, Security (+ optional
    /// VNC-Auth using `password`), ClientInit/ServerInit, then request our
    /// preferred pixel format and the Raw encoding.
    ///
    /// `password` is required only if the server insists on VNC-Auth; pass
    /// `None` for unauthenticated servers (which additionally require
    /// [`allow_unauthenticated`](Self::allow_unauthenticated)).
    pub fn handshake(&mut self, password: Option<&[u8]>) -> Result<&ServerInit> {
        let server_version = rfb::read_protocol_version(&mut self.stream)?;
        let chosen = rfb::choose_protocol_version(server_version)?;
        rfb::write_protocol_version(&mut self.stream, chosen)?;

        let offered = rfb::read_security_types(&mut self.stream)?;
        let security =
            rfb::select_security_type(&offered, password.is_some(), self.allow_unauthenticated)?;
        rfb::write_security_type(&mut self.stream, security)?;

        if security == SECURITY_VNC_AUTH {
            let password = password.ok_or(RfbError::PasswordRequired)?;
            let challenge = rfb::read_vnc_challenge(&mut self.stream)?;
            let response = rfb::vnc_auth_response(password, &challenge);
            self.stream.write_all(&response)?;
        }

        // RFB 3.8 always sends a SecurityResult; 3.7 sends it only after
        // VNC-Auth (not after None).
        if security == SECURITY_VNC_AUTH || chosen.1 >= 8 {
            rfb::read_security_result(&mut self.stream)?;
        }

        rfb::write_client_init(&mut self.stream, true)?;
        let server_init = rfb::read_server_init(&mut self.stream)?;

        // Ask the server to speak our easy-to-decode format and Raw encoding.
        rfb::write_set_pixel_format(&mut self.stream, &self.pixel_format)?;
        rfb::write_set_encodings(&mut self.stream, &[Encoding::Raw])?;
        self.stream.flush()?;

        self.server_init = Some(server_init);
        Ok(self.server_init.as_ref().expect("just set"))
    }

    /// Request and decode a full-screen framebuffer as RGBA.
    ///
    /// Sends a non-incremental `FramebufferUpdateRequest` covering the whole
    /// desktop and decodes the resulting Raw `FramebufferUpdate`.
    pub fn capture_framebuffer(&mut self) -> Result<Framebuffer> {
        let (width, height) = {
            let si = self.server_init.as_ref().ok_or_else(|| {
                RfbError::Malformed("capture_framebuffer called before handshake".into())
            })?;
            (si.width, si.height)
        };

        rfb::write_framebuffer_update_request(&mut self.stream, false, 0, 0, width, height)?;
        self.stream.flush()?;

        let mut fb = Framebuffer::new(width, height);
        rfb::read_framebuffer_update(&mut self.stream, &self.pixel_format, &mut fb)?;
        Ok(fb)
    }

    /// Encode an input sequence onto the stream, in order, and flush.
    ///
    /// This is the single thin wrapper every input verb funnels through: the
    /// sequence itself is built by the pure functions in [`crate::input`], and
    /// this method only writes their exact bytes.
    pub fn send_input(&mut self, events: &[InputEvent]) -> Result<()> {
        for event in events {
            event.encode(&mut self.stream)?;
        }
        self.stream.flush()?;
        Ok(())
    }

    /// Type `text` into the guest as a `KeyEvent` sequence (Shift-wrapping
    /// shifted characters). See [`crate::input::type_text`].
    pub fn type_text(&mut self, text: &str) -> Result<()> {
        let events = input::type_text(text)?;
        self.send_input(&events)
    }

    /// Send a key or chord (e.g. `return`, `ctrl+c`, `cmd+q`). See
    /// [`crate::input::key_combo`].
    pub fn key(&mut self, combo: &str) -> Result<()> {
        let events = input::key_combo(combo)?;
        self.send_input(&events)
    }

    /// Move the pointer to `(x, y)` (framebuffer pixels), no buttons held.
    pub fn move_to(&mut self, x: u16, y: u16) -> Result<()> {
        self.send_input(&input::move_seq(x, y))
    }

    /// Left-click at `(x, y)`: move → button-down → button-up.
    pub fn click(&mut self, x: u16, y: u16) -> Result<()> {
        self.click_button(x, y, MouseButton::Left)
    }

    /// Click `button` at `(x, y)`: move → button-down → button-up.
    pub fn click_button(&mut self, x: u16, y: u16, button: MouseButton) -> Result<()> {
        self.send_input(&input::click_seq(x, y, button))
    }

    /// Drag `button` from `from` to `to` (framebuffer pixels).
    pub fn drag(&mut self, from: (u16, u16), to: (u16, u16), button: MouseButton) -> Result<()> {
        self.send_input(&input::drag_seq(from, to, button))
    }

    /// Consume the client and return the underlying stream.
    pub fn into_inner(self) -> S {
        self.stream
    }
}

impl VncClient<TcpStream> {
    /// Connect a TCP socket to the endpoint in `url`, run the handshake (using
    /// the URL's password when present), and return a ready client.
    /// Unauthenticated (None) servers are refused; see [`Self::connect_with`].
    pub fn connect(url: &VncUrl) -> Result<Self> {
        Self::connect_with(url, false)
    }

    /// [`connect`](Self::connect), with an explicit choice whether a server
    /// offering only security type None is accepted.
    pub fn connect_with(url: &VncUrl, allow_unauthenticated: bool) -> Result<Self> {
        let stream = TcpStream::connect(url.socket_addr())?;
        let mut client = VncClient::new(stream).allow_unauthenticated(allow_unauthenticated);
        let password = url.password.as_deref().map(str::as_bytes);
        client.handshake(password)?;
        Ok(client)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A duplex stream mock: reads pull from a canned server script, writes are
    /// captured so the test can assert the client's outbound bytes.
    struct DuplexMock {
        server_to_client: Cursor<Vec<u8>>,
        client_to_server: Vec<u8>,
    }

    impl Read for DuplexMock {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.server_to_client.read(buf)
        }
    }
    impl Write for DuplexMock {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.client_to_server.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Assemble a canned server script for a full None-auth session that serves
    /// a 1x1 red framebuffer.
    fn server_script_none_auth() -> Vec<u8> {
        let mut s = Vec::new();
        s.extend_from_slice(b"RFB 003.008\n"); // ProtocolVersion
        s.push(1); // one security type
        s.push(rfb::SECURITY_NONE);
        s.extend_from_slice(&0u32.to_be_bytes()); // SecurityResult = OK (3.8)
        // ServerInit: 1x1, rgba_32, name "vm"
        s.extend_from_slice(&1u16.to_be_bytes());
        s.extend_from_slice(&1u16.to_be_bytes());
        PixelFormat::rgba_32().write(&mut s).unwrap();
        s.extend_from_slice(&2u32.to_be_bytes());
        s.extend_from_slice(b"vm");
        // FramebufferUpdate: one Raw rect, 1x1 red (B,G,R,X = 0,0,255,0)
        s.push(0); // msg type
        s.push(0); // padding
        s.extend_from_slice(&1u16.to_be_bytes()); // rects
        s.extend_from_slice(&0u16.to_be_bytes()); // x
        s.extend_from_slice(&0u16.to_be_bytes()); // y
        s.extend_from_slice(&1u16.to_be_bytes()); // w
        s.extend_from_slice(&1u16.to_be_bytes()); // h
        s.extend_from_slice(&0i32.to_be_bytes()); // Raw
        s.extend_from_slice(&[0, 0, 255, 0]); // red pixel
        s
    }

    #[test]
    fn full_none_auth_session_captures_framebuffer() {
        let mock = DuplexMock {
            server_to_client: Cursor::new(server_script_none_auth()),
            client_to_server: Vec::new(),
        };
        let mut client = VncClient::new(mock).allow_unauthenticated(true);
        let si = client.handshake(None).unwrap().clone();
        assert_eq!((si.width, si.height), (1, 1));
        assert_eq!(si.name, "vm");

        let fb = client.capture_framebuffer().unwrap();
        assert_eq!(fb.rgba, vec![255, 0, 0, 255]);

        // Check the client's outbound bytes: ProtocolVersion, security-type
        // selection, ClientInit, SetPixelFormat, SetEncodings, then the
        // FramebufferUpdateRequest.
        let out = client.into_inner().client_to_server;
        let mut expected = Vec::new();
        expected.extend_from_slice(b"RFB 003.008\n");
        expected.push(rfb::SECURITY_NONE); // chosen security
        expected.push(1); // ClientInit shared flag
        rfb::write_set_pixel_format(&mut expected, &PixelFormat::rgba_32()).unwrap();
        rfb::write_set_encodings(&mut expected, &[Encoding::Raw]).unwrap();
        rfb::write_framebuffer_update_request(&mut expected, false, 0, 0, 1, 1).unwrap();
        assert_eq!(out, expected);
    }

    /// A VNC-Auth session: the client must return the DES response and then
    /// proceed to ServerInit.
    fn server_script_vnc_auth(challenge: [u8; 16]) -> Vec<u8> {
        let mut s = Vec::new();
        s.extend_from_slice(b"RFB 003.008\n");
        s.push(1);
        s.push(rfb::SECURITY_VNC_AUTH);
        s.extend_from_slice(&challenge); // 16-byte challenge
        s.extend_from_slice(&0u32.to_be_bytes()); // SecurityResult OK
        s.extend_from_slice(&1u16.to_be_bytes()); // width
        s.extend_from_slice(&1u16.to_be_bytes()); // height
        PixelFormat::rgba_32().write(&mut s).unwrap();
        s.extend_from_slice(&0u32.to_be_bytes()); // empty name
        s
    }

    #[test]
    fn vnc_auth_session_sends_des_response() {
        let mut challenge = [0u8; 16];
        for (i, b) in challenge.iter_mut().enumerate() {
            *b = i as u8;
        }
        let mock = DuplexMock {
            server_to_client: Cursor::new(server_script_vnc_auth(challenge)),
            client_to_server: Vec::new(),
        };
        let mut client = VncClient::new(mock);
        client.handshake(Some(b"pas5word")).unwrap();

        let out = client.into_inner().client_to_server;
        // Bytes after "RFB 003.008\n" + chosen security byte are the 16-byte
        // DES response (the openssl-golden value).
        let prefix = b"RFB 003.008\n".len() + 1;
        let response = &out[prefix..prefix + 16];
        assert_eq!(
            response,
            &[
                0xa4, 0x54, 0x23, 0x3e, 0xfd, 0x72, 0xf1, 0xdb, 0xf9, 0x52, 0xfe, 0x2f, 0x59, 0x86,
                0x53, 0x62,
            ]
        );
    }

    #[test]
    fn vnc_auth_without_password_errors() {
        let mock = DuplexMock {
            server_to_client: Cursor::new(server_script_vnc_auth([0u8; 16])),
            client_to_server: Vec::new(),
        };
        let mut client = VncClient::new(mock);
        match client.handshake(None) {
            Err(RfbError::PasswordRequired) => {}
            other => panic!("expected PasswordRequired, got {other:?}"),
        }
    }

    // Falsifying mutation: initialise `allow_unauthenticated: true` in
    // `VncClient::new` -> the default client accepts None and this goes red.
    #[test]
    fn none_only_server_refused_by_default_client() {
        let mock = DuplexMock {
            server_to_client: Cursor::new(server_script_none_auth()),
            client_to_server: Vec::new(),
        };
        let mut client = VncClient::new(mock);
        match client.handshake(None) {
            Err(RfbError::UnauthenticatedRefused(_)) => {}
            other => panic!("expected UnauthenticatedRefused, got {other:?}"),
        }
        // Only our ProtocolVersion went out: no security-type selection.
        assert_eq!(client.into_inner().client_to_server, b"RFB 003.008\n");
    }

    #[test]
    fn capture_before_handshake_errors() {
        let mock = DuplexMock {
            server_to_client: Cursor::new(Vec::new()),
            client_to_server: Vec::new(),
        };
        let mut client = VncClient::new(mock);
        assert!(client.capture_framebuffer().is_err());
    }

    /// A client with no server script — input verbs need no server traffic, so
    /// we can drive them and inspect the outbound bytes directly.
    fn input_only_client() -> VncClient<DuplexMock> {
        VncClient::new(DuplexMock {
            server_to_client: Cursor::new(Vec::new()),
            client_to_server: Vec::new(),
        })
    }

    #[test]
    fn click_writes_move_down_up_bytes() {
        let mut client = input_only_client();
        client.click(100, 200).unwrap();
        let out = client.into_inner().client_to_server;
        // move (mask 0), left-down (mask 1), up (mask 0), all at (100,200).
        assert_eq!(
            out,
            input::encode_all(&input::click_seq(100, 200, MouseButton::Left))
        );
        assert_eq!(
            out,
            vec![
                5, 0x00, 0x00, 0x64, 0x00, 0xc8, // move
                5, 0x01, 0x00, 0x64, 0x00, 0xc8, // left down
                5, 0x00, 0x00, 0x64, 0x00, 0xc8, // up
            ]
        );
    }

    #[test]
    fn type_text_writes_shifted_sequence() {
        let mut client = input_only_client();
        client.type_text("Ab!").unwrap();
        let out = client.into_inner().client_to_server;
        assert_eq!(out, input::encode_all(&input::type_text("Ab!").unwrap()));
    }

    #[test]
    fn key_combo_writes_chord() {
        let mut client = input_only_client();
        client.key("ctrl+c").unwrap();
        let out = client.into_inner().client_to_server;
        assert_eq!(out, input::encode_all(&input::key_combo("ctrl+c").unwrap()));
    }

    #[test]
    fn drag_writes_press_move_release() {
        let mut client = input_only_client();
        client.drag((10, 20), (30, 40), MouseButton::Left).unwrap();
        let out = client.into_inner().client_to_server;
        assert_eq!(
            out,
            input::encode_all(&input::drag_seq((10, 20), (30, 40), MouseButton::Left))
        );
    }
}
