// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// `unsafe` is denied crate-wide; the sole exception is the VM3 macOS Vision FFI
// boundary (`ocr::vision`), which locally `#![allow(unsafe_code)]` and documents
// each `unsafe` block. Everything else — the RFB codec, client, input, and the
// OCR trait + coordinate transform — remains unsafe-free.
#![deny(unsafe_code)]

//! `ah-vm-computer-use` — VM-powered Computer Use substrate (**VM1**).
//!
//! A minimal, dependency-light **RFB 3.8 / VNC client** that connects to the
//! VNC server a hypervisor exposes for a guest VM (on Apple Silicon, Tart's
//! `tart run <vm> --vnc-experimental`) and captures the guest framebuffer as a
//! decoded **RGBA** image. This is the foundation the screenshot/OCR verbs
//! (VM3/VM4) build on; input injection (VM2) rides the same connection.
//!
//! # Design: a byte-buffer codec, not a socket
//!
//! Every RFB message has an [`encode`](rfb)/[`decode`](rfb) function that
//! operates on a generic [`std::io::Read`] / [`std::io::Write`] — never a live
//! `TcpStream`. [`client::VncClient`] is generic over `S: Read + Write` and
//! merely sequences those functions. The consequence: the entire protocol is
//! unit-testable by feeding **captured/synthetic RFB byte sequences** through
//! an in-memory [`std::io::Cursor`] and asserting the parsed structures — and
//! the same client drives a real [`std::net::TcpStream`] in production and a
//! loopback socket in the integration tests, with identical code.
//!
//! # Scope (VM1)
//!
//! - ProtocolVersion / Security / VNC-Authentication / ClientInit / ServerInit
//!   handshake ([`rfb`]).
//! - `SetPixelFormat`, `SetEncodings`, `FramebufferUpdateRequest` →
//!   `FramebufferUpdate` with the mandatory-to-implement **Raw** encoding
//!   decoded into [`Framebuffer`] RGBA.
//! - [`connect`](client::VncClient::connect) parsing a `vnc://user:pass@host:port`
//!   URL and [`capture_framebuffer`](client::VncClient::capture_framebuffer).
//! - A host-gated [`tart`] helper that launches `--vnc-experimental` and parses
//!   the printed endpoint (macOS only).
//!
//! An efficient encoding (ZRLE/Tight) is **deferred** — advertising Raw-only is
//! spec-valid (Raw, encoding `0`, is mandatory-to-implement for every RFB
//! server), so a screenshot always works. See `rfb::Encoding` for the note.

pub mod client;
pub mod error;
pub mod input;
pub mod ocr;
pub mod rfb;
pub mod screen;
pub mod url;

#[cfg(target_os = "macos")]
pub mod tart;

pub use client::VncClient;
pub use error::{Result, RfbError};
pub use input::{InputEvent, MouseButton};
pub use ocr::{BoundingBox, Ocr, TextObservation, default_backend, vision_norm_to_pixel};
pub use rfb::{Framebuffer, PixelFormat, ServerInit};
pub use screen::{Clock, Desktop, ManualClock, MatchStrategy, Screen, SystemClock, WaitConfig};
pub use url::VncUrl;
