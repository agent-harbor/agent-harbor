// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The RFB 3.8 wire codec: handshake, pixel format, client/server messages, and
//! framebuffer decoding (the mandatory Raw encoding and the efficient ZRLE
//! encoding).
//!
//! Every function here reads from a [`std::io::Read`] or writes to a
//! [`std::io::Write`] and never touches a socket directly, so the whole
//! protocol is exercised in unit tests by feeding synthetic byte buffers
//! through an in-memory [`std::io::Cursor`]. [`crate::client::VncClient`]
//! sequences these functions over a live stream.

pub mod auth;
mod io;
pub(crate) mod zrle;

use crate::error::{Result, RfbError};
use io::{read_i32, read_u8, read_u16, read_u32, write_i32, write_u8, write_u16, write_u32};
use std::io::{Read, Write};

pub use auth::{CHALLENGE_LEN, vnc_auth_response};

// ---------------------------------------------------------------------------
// ProtocolVersion
// ---------------------------------------------------------------------------

/// The RFB protocol version this client speaks (3.8, RFC 6143).
pub const RFB_VERSION: (u8, u8) = (3, 8);

/// Read the 12-byte `RFB 003.0xx\n` ProtocolVersion string a server sends first.
///
/// Returns the `(major, minor)` version. Errors if the bytes are not a
/// well-formed `RFB 003.NNN\n` banner.
pub fn read_protocol_version<R: Read>(r: &mut R) -> Result<(u8, u8)> {
    let mut buf = [0u8; 12];
    r.read_exact(&mut buf)?;
    parse_protocol_version(&buf)
}

fn parse_protocol_version(buf: &[u8; 12]) -> Result<(u8, u8)> {
    let s = std::str::from_utf8(buf).map_err(|_| RfbError::ProtocolVersion(format!("{buf:?}")))?;
    // Expected exactly: "RFB 003.008\n"
    let bad = || RfbError::ProtocolVersion(s.to_string());
    let rest = s.strip_prefix("RFB ").ok_or_else(bad)?;
    let rest = rest.strip_suffix('\n').ok_or_else(bad)?;
    let (major, minor) = rest.split_once('.').ok_or_else(bad)?;
    let major: u8 = major.parse().map_err(|_| bad())?;
    let minor: u16 = minor.parse().map_err(|_| bad())?;
    let minor = u8::try_from(minor).map_err(|_| bad())?;
    Ok((major, minor))
}

/// Write our `RFB 003.008\n` ProtocolVersion reply.
pub fn write_protocol_version<W: Write>(w: &mut W, version: (u8, u8)) -> Result<()> {
    let banner = format!("RFB {:03}.{:03}\n", version.0, version.1);
    w.write_all(banner.as_bytes())?;
    Ok(())
}

/// Given the server's advertised version, choose the version to reply with.
///
/// We speak 3.8 but never claim to be newer than the server. VM1 requires the
/// list-based security handshake introduced in 3.7 (Tart's
/// Virtualization.framework VNC is 3.8); older 3.3 servers are rejected with a
/// clear error rather than silently mis-handshaking.
pub fn choose_protocol_version(server: (u8, u8)) -> Result<(u8, u8)> {
    if server.0 != 3 || server.1 < 7 {
        return Err(RfbError::ProtocolVersion(format!(
            "server offered RFB {:03}.{:03}; VM1 requires >= 3.7",
            server.0, server.1
        )));
    }
    let minor = server.1.min(RFB_VERSION.1);
    Ok((RFB_VERSION.0, minor))
}

// ---------------------------------------------------------------------------
// Security handshake
// ---------------------------------------------------------------------------

/// RFB security type: no authentication.
pub const SECURITY_NONE: u8 = 1;
/// RFB security type: VNC (DES challenge/response) authentication.
pub const SECURITY_VNC_AUTH: u8 = 2;

/// Read the server's list of security types (RFB 3.7+ form).
///
/// If the count is `0`, the server is refusing the connection and follows with
/// a reason string, surfaced as [`RfbError::SecurityHandshakeFailed`].
pub fn read_security_types<R: Read>(r: &mut R) -> Result<Vec<u8>> {
    let count = read_u8(r)?;
    if count == 0 {
        let reason = read_string_u32(r)?;
        return Err(RfbError::SecurityHandshakeFailed(reason));
    }
    let mut types = vec![0u8; count as usize];
    r.read_exact(&mut types)?;
    Ok(types)
}

/// Pick the security type to use from the server's offer.
///
/// Prefers None when available and no password is supplied; otherwise selects
/// VNC-Auth if the server offers it. Returns the chosen type byte.
pub fn select_security_type(offered: &[u8], have_password: bool) -> Result<u8> {
    if !have_password && offered.contains(&SECURITY_NONE) {
        return Ok(SECURITY_NONE);
    }
    if offered.contains(&SECURITY_VNC_AUTH) {
        return Ok(SECURITY_VNC_AUTH);
    }
    if offered.contains(&SECURITY_NONE) {
        return Ok(SECURITY_NONE);
    }
    Err(RfbError::UnsupportedSecurity(offered.to_vec()))
}

/// Write the client's chosen security-type byte.
pub fn write_security_type<W: Write>(w: &mut W, ty: u8) -> Result<()> {
    write_u8(w, ty)
}

/// Read the server's 16-byte VNC-Auth challenge.
pub fn read_vnc_challenge<R: Read>(r: &mut R) -> Result<[u8; CHALLENGE_LEN]> {
    let mut challenge = [0u8; CHALLENGE_LEN];
    r.read_exact(&mut challenge)?;
    Ok(challenge)
}

/// Read the `SecurityResult` word. `0` is success; anything else is an auth
/// failure (RFB 3.8 appends a reason string, which we surface).
pub fn read_security_result<R: Read>(r: &mut R) -> Result<()> {
    let result = read_u32(r)?;
    if result == 0 {
        return Ok(());
    }
    // RFB 3.8: failure is followed by a reason string. Some servers close the
    // stream instead; treat an absent reason as empty rather than erroring on
    // the read.
    let reason = read_string_u32(r).unwrap_or_default();
    Err(RfbError::AuthFailed(if reason.is_empty() {
        format!("SecurityResult = {result}")
    } else {
        reason
    }))
}

// ---------------------------------------------------------------------------
// ClientInit / ServerInit
// ---------------------------------------------------------------------------

/// Write ClientInit (a single shared-desktop flag).
pub fn write_client_init<W: Write>(w: &mut W, shared: bool) -> Result<()> {
    write_u8(w, u8::from(shared))
}

/// The `ServerInit` message: framebuffer geometry, the server's native pixel
/// format, and the desktop name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInit {
    /// Framebuffer width in pixels.
    pub width: u16,
    /// Framebuffer height in pixels.
    pub height: u16,
    /// The server's native pixel format (before any `SetPixelFormat`).
    pub pixel_format: PixelFormat,
    /// Desktop name (UTF-8, best effort).
    pub name: String,
}

/// Read the ServerInit message.
pub fn read_server_init<R: Read>(r: &mut R) -> Result<ServerInit> {
    let width = read_u16(r)?;
    let height = read_u16(r)?;
    let pixel_format = PixelFormat::read(r)?;
    let name = read_string_u32(r)?;
    Ok(ServerInit {
        width,
        height,
        pixel_format,
        name,
    })
}

// ---------------------------------------------------------------------------
// PixelFormat
// ---------------------------------------------------------------------------

/// An RFB `PIXEL_FORMAT` (16 bytes on the wire).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelFormat {
    /// Bits per pixel (8, 16 or 32).
    pub bits_per_pixel: u8,
    /// Colour depth (significant bits per pixel).
    pub depth: u8,
    /// `true` if multi-byte pixels are big-endian on the wire.
    pub big_endian: bool,
    /// `true` for direct-colour (RGB); palette mode is not supported by VM1.
    pub true_color: bool,
    /// Maximum value of the red channel (e.g. 255 for 8 bits).
    pub red_max: u16,
    /// Maximum value of the green channel.
    pub green_max: u16,
    /// Maximum value of the blue channel.
    pub blue_max: u16,
    /// Right-shift to isolate red within a pixel word.
    pub red_shift: u8,
    /// Right-shift to isolate green.
    pub green_shift: u8,
    /// Right-shift to isolate blue.
    pub blue_shift: u8,
}

impl PixelFormat {
    /// The 32-bpp true-colour format VM1 requests via `SetPixelFormat`, chosen
    /// so decoding is a trivial channel extraction. Little-endian, with
    /// R,G,B at shifts 16,8,0 (memory order B,G,R,X).
    pub fn rgba_32() -> Self {
        PixelFormat {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: false,
            true_color: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
        }
    }

    /// Bytes occupied by one pixel on the wire.
    pub fn bytes_per_pixel(&self) -> usize {
        (self.bits_per_pixel as usize).div_ceil(8)
    }

    /// Read a 16-byte PixelFormat (4 fields + 3 maxima + 3 shifts + 3 padding).
    pub fn read<R: Read>(r: &mut R) -> Result<Self> {
        let bits_per_pixel = read_u8(r)?;
        let depth = read_u8(r)?;
        let big_endian = read_u8(r)? != 0;
        let true_color = read_u8(r)? != 0;
        let red_max = read_u16(r)?;
        let green_max = read_u16(r)?;
        let blue_max = read_u16(r)?;
        let red_shift = read_u8(r)?;
        let green_shift = read_u8(r)?;
        let blue_shift = read_u8(r)?;
        let mut _padding = [0u8; 3];
        r.read_exact(&mut _padding)?;
        Ok(PixelFormat {
            bits_per_pixel,
            depth,
            big_endian,
            true_color,
            red_max,
            green_max,
            blue_max,
            red_shift,
            green_shift,
            blue_shift,
        })
    }

    /// Write the 16-byte PixelFormat.
    pub fn write<W: Write>(&self, w: &mut W) -> Result<()> {
        write_u8(w, self.bits_per_pixel)?;
        write_u8(w, self.depth)?;
        write_u8(w, u8::from(self.big_endian))?;
        write_u8(w, u8::from(self.true_color))?;
        write_u16(w, self.red_max)?;
        write_u16(w, self.green_max)?;
        write_u16(w, self.blue_max)?;
        write_u8(w, self.red_shift)?;
        write_u8(w, self.green_shift)?;
        write_u8(w, self.blue_shift)?;
        w.write_all(&[0u8; 3])?;
        Ok(())
    }

    /// Assemble one pixel's raw word from its `bytes_per_pixel` wire bytes,
    /// honouring the endianness flag.
    fn assemble(&self, bytes: &[u8]) -> u32 {
        let mut word: u32 = 0;
        if self.big_endian {
            for &b in bytes {
                word = (word << 8) | u32::from(b);
            }
        } else {
            for &b in bytes.iter().rev() {
                word = (word << 8) | u32::from(b);
            }
        }
        word
    }

    /// Decode one raw pixel word into 8-bit `(r, g, b)`, scaling each channel
    /// from its `*_max` range up to `0..=255`.
    fn to_rgb(&self, word: u32) -> (u8, u8, u8) {
        (
            scale_channel(word >> self.red_shift, self.red_max),
            scale_channel(word >> self.green_shift, self.green_max),
            scale_channel(word >> self.blue_shift, self.blue_max),
        )
    }
}

fn scale_channel(shifted: u32, max: u16) -> u8 {
    if max == 0 {
        return 0;
    }
    let raw = shifted & u32::from(max);
    // Scale raw in 0..=max to 0..=255 with rounding.
    ((raw * 255 + u32::from(max) / 2) / u32::from(max)) as u8
}

// ---------------------------------------------------------------------------
// Encodings
// ---------------------------------------------------------------------------

/// A framebuffer encoding number this client decodes (RFC 6143 §7.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum Encoding {
    /// Uncompressed pixels, row-major. Mandatory-to-implement (RFC 6143 §7.7.1).
    Raw = 0,
    /// Zlib Run-Length Encoding (RFC 6143 §7.7.6): 64x64 tiles, each raw,
    /// solid, palette-packed or run-length encoded, inside one zlib stream per
    /// connection.
    Zrle = 16,
}

impl Encoding {
    /// The encoding a rectangle header's `encoding-type` names, if this client
    /// decodes it.
    pub fn from_wire(value: i32) -> Option<Self> {
        match value {
            0 => Some(Encoding::Raw),
            16 => Some(Encoding::Zrle),
            _ => None,
        }
    }
}

/// The encodings the client advertises in `SetEncodings`, most preferred
/// first: ZRLE, then Raw as the fallback every server implements. A server
/// that does not implement ZRLE sends Raw (RFC 6143 §7.5.2: Raw is always
/// available, listed or not).
pub const CLIENT_ENCODINGS: [Encoding; 2] = [Encoding::Zrle, Encoding::Raw];

// ---------------------------------------------------------------------------
// Client -> Server messages
// ---------------------------------------------------------------------------

const MSG_SET_PIXEL_FORMAT: u8 = 0;
const MSG_SET_ENCODINGS: u8 = 2;
const MSG_FRAMEBUFFER_UPDATE_REQUEST: u8 = 3;
const MSG_KEY_EVENT: u8 = 4;
const MSG_POINTER_EVENT: u8 = 5;

const SMSG_FRAMEBUFFER_UPDATE: u8 = 0;
const SMSG_SET_COLOUR_MAP_ENTRIES: u8 = 1;
const SMSG_BELL: u8 = 2;
const SMSG_SERVER_CUT_TEXT: u8 = 3;

/// `PointerEvent` button-mask bit for the left mouse button (RFC 6143 §7.5.5).
pub const BUTTON_LEFT: u8 = 1 << 0;
/// `PointerEvent` button-mask bit for the middle mouse button.
pub const BUTTON_MIDDLE: u8 = 1 << 1;
/// `PointerEvent` button-mask bit for the right mouse button.
pub const BUTTON_RIGHT: u8 = 1 << 2;

/// Encode a `SetPixelFormat` message asking the server to send pixels in `pf`.
pub fn write_set_pixel_format<W: Write>(w: &mut W, pf: &PixelFormat) -> Result<()> {
    write_u8(w, MSG_SET_PIXEL_FORMAT)?;
    w.write_all(&[0u8; 3])?; // padding
    pf.write(w)?;
    Ok(())
}

/// Encode a `SetEncodings` message advertising the given encodings, in order of
/// preference.
pub fn write_set_encodings<W: Write>(w: &mut W, encodings: &[Encoding]) -> Result<()> {
    write_u8(w, MSG_SET_ENCODINGS)?;
    write_u8(w, 0)?; // padding
    write_u16(w, encodings.len() as u16)?;
    for e in encodings {
        write_i32(w, *e as i32)?;
    }
    Ok(())
}

/// Encode a `FramebufferUpdateRequest`. Set `incremental = false` for a full
/// refresh (the first request after connecting must be non-incremental).
pub fn write_framebuffer_update_request<W: Write>(
    w: &mut W,
    incremental: bool,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
) -> Result<()> {
    write_u8(w, MSG_FRAMEBUFFER_UPDATE_REQUEST)?;
    write_u8(w, u8::from(incremental))?;
    write_u16(w, x)?;
    write_u16(w, y)?;
    write_u16(w, width)?;
    write_u16(w, height)?;
    Ok(())
}

/// Encode a `PointerEvent` (RFC 6143 §7.5.5): the pointer is at `(x, y)` in
/// framebuffer pixels with the currently-pressed buttons given by `button_mask`
/// (bit 0 = left, bit 1 = middle, bit 2 = right — see [`BUTTON_LEFT`] etc.).
///
/// A click is expressed as three events at the same coordinates: mask `0`
/// (move), mask with the button bit set (press), mask `0` again (release).
///
/// Wire shape (6 bytes): `u8 type=5`, `u8 button-mask`, `u16 x`, `u16 y`.
pub fn write_pointer_event<W: Write>(w: &mut W, button_mask: u8, x: u16, y: u16) -> Result<()> {
    write_u8(w, MSG_POINTER_EVENT)?;
    write_u8(w, button_mask)?;
    write_u16(w, x)?;
    write_u16(w, y)?;
    Ok(())
}

/// Encode a `KeyEvent` (RFC 6143 §7.5.4): press (`down = true`) or release
/// (`down = false`) the key identified by the X11 `keysym`.
///
/// Wire shape (8 bytes): `u8 type=4`, `u8 down-flag`, `u16 padding`,
/// `u32 keysym` (big-endian).
pub fn write_key_event<W: Write>(w: &mut W, down: bool, keysym: u32) -> Result<()> {
    write_u8(w, MSG_KEY_EVENT)?;
    write_u8(w, u8::from(down))?;
    write_u16(w, 0)?; // padding
    write_u32(w, keysym)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Framebuffer + Server -> Client FramebufferUpdate
// ---------------------------------------------------------------------------

/// A decoded framebuffer: `width * height` pixels of **RGBA** (`alpha = 255`),
/// row-major, top-left origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Framebuffer {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// `width * height * 4` bytes, RGBA order.
    pub rgba: Vec<u8>,
}

impl Framebuffer {
    /// Allocate a zeroed (opaque black) framebuffer of the given size.
    pub fn new(width: u16, height: u16) -> Self {
        let mut rgba = vec![0u8; width as usize * height as usize * 4];
        for px in rgba.chunks_exact_mut(4) {
            px[3] = 255; // opaque
        }
        Framebuffer {
            width,
            height,
            rgba,
        }
    }

    /// Write one RGBA pixel at `(x, y)` (no-op if out of bounds).
    fn put(&mut self, x: u16, y: u16, r: u8, g: u8, b: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = (y as usize * self.width as usize + x as usize) * 4;
        self.rgba[idx] = r;
        self.rgba[idx + 1] = g;
        self.rgba[idx + 2] = b;
        self.rgba[idx + 3] = 255;
    }
}

/// A single rectangle header inside a `FramebufferUpdate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RectHeader {
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    encoding: i32,
}

fn read_rect_header<R: Read>(r: &mut R) -> Result<RectHeader> {
    Ok(RectHeader {
        x: read_u16(r)?,
        y: read_u16(r)?,
        width: read_u16(r)?,
        height: read_u16(r)?,
        encoding: read_i32(r)?,
    })
}

/// How many rectangles of one `FramebufferUpdate` the server sent in each
/// encoding. RFB has the server choose an encoding per rectangle from the
/// client's list, so this is how a client sees which one a server uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpdateEncodings {
    /// Rectangles in Raw.
    pub raw: u16,
    /// Rectangles in ZRLE.
    pub zrle: u16,
}

impl std::fmt::Display for UpdateEncodings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ZRLE {} rects, Raw {} rects", self.zrle, self.raw)
    }
}

/// Decodes the `FramebufferUpdate` messages of **one connection**.
///
/// It holds the state an encoding keeps between rectangles: ZRLE's zlib
/// stream spans every ZRLE rectangle the server sends on the connection, so a
/// connection needs one decoder that sees all of its updates, in order. A new
/// connection needs a new decoder.
///
/// An error from [`read_framebuffer_update`](Self::read_framebuffer_update)
/// is not recoverable: the RFB stream (and, for ZRLE, the zlib stream) has
/// stopped at an unknown point, so every later update on the connection would
/// be misread. Drop the connection and reconnect.
#[derive(Debug)]
pub struct FramebufferDecoder {
    zrle: zrle::ZrleDecoder,
    last_update: UpdateEncodings,
}

impl Default for FramebufferDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FramebufferDecoder {
    /// A decoder for a connection that has received no framebuffer data yet.
    pub fn new() -> Self {
        FramebufferDecoder {
            zrle: zrle::ZrleDecoder::new(),
            last_update: UpdateEncodings::default(),
        }
    }

    /// The encodings of the rectangles in the most recent update this decoder
    /// read (all zero before the first, and counting only the rectangles read
    /// before an error).
    pub fn last_update_encodings(&self) -> UpdateEncodings {
        self.last_update
    }

    /// Read a `FramebufferUpdate` message and apply every rectangle into `fb`,
    /// decoding pixels according to `pf`.
    ///
    /// Returns the number of rectangles applied. A rectangle in an encoding
    /// this client does not decode yields [`RfbError::UnsupportedEncoding`];
    /// a server only sends one if it ignores the client's `SetEncodings`.
    pub fn read_framebuffer_update<R: Read>(
        &mut self,
        r: &mut R,
        pf: &PixelFormat,
        fb: &mut Framebuffer,
    ) -> Result<u16> {
        skip_to_framebuffer_update(r)?;
        let _padding = read_u8(r)?;
        let num_rects = read_u16(r)?;
        let area_limit = MAX_UPDATE_AREA_FACTOR * u64::from(fb.width) * u64::from(fb.height);
        let mut area = 0u64;
        self.last_update = UpdateEncodings::default();
        for _ in 0..num_rects {
            let header = read_rect_header(r)?;
            // An encoding the client never advertised (a pseudo-encoding's
            // x/y/w/h need not be a region) is reported as such first.
            let encoding = Encoding::from_wire(header.encoding)
                .ok_or(RfbError::UnsupportedEncoding(header.encoding))?;
            check_rect_inside(&header, fb)?;
            area += u64::from(header.width) * u64::from(header.height);
            if area > area_limit {
                return Err(RfbError::Malformed(format!(
                    "FramebufferUpdate covers more than {MAX_UPDATE_AREA_FACTOR} framebuffers \
                     ({area} pixels of a {}x{} framebuffer)",
                    fb.width, fb.height
                )));
            }
            match encoding {
                Encoding::Raw => {
                    self.last_update.raw += 1;
                    decode_raw_rect(r, pf, &header, fb)?;
                }
                Encoding::Zrle => {
                    self.last_update.zrle += 1;
                    self.zrle.decode_rect(r, pf, &header, fb)?;
                }
            }
        }
        Ok(num_rects)
    }
}

/// The most pixels one `FramebufferUpdate` may cover, in framebuffers' worth.
///
/// An update normally covers each changed pixel once; a full-screen response
/// covers the framebuffer once. Rectangles may overlap, so the bound is
/// generous, but it must exist: the ZRLE zlib stream is shared, so a repeated
/// full-frame rectangle costs a server a few dozen bytes on the wire and the
/// client a full frame of decoding, and an update may hold 65535 of them.
pub const MAX_UPDATE_AREA_FACTOR: u64 = 4;

/// Read server messages up to and including the next `FramebufferUpdate`'s
/// type byte.
///
/// RFC 6143 §7.6 lets a server send SetColourMapEntries, Bell and
/// ServerCutText at any time (TigerVNC sends ServerCutText when the guest's
/// clipboard changes); none of them concerns the framebuffer, so they are
/// read and discarded without buffering their contents. Any other type is an
/// error.
fn skip_to_framebuffer_update<R: Read>(r: &mut R) -> Result<()> {
    loop {
        match read_u8(r)? {
            SMSG_FRAMEBUFFER_UPDATE => return Ok(()),
            SMSG_SET_COLOUR_MAP_ENTRIES => {
                let _padding = read_u8(r)?;
                let _first_colour = read_u16(r)?;
                let colours = read_u16(r)?;
                skip_bytes(r, u64::from(colours) * 6)?; // u16 red, green, blue
            }
            SMSG_BELL => {}
            SMSG_SERVER_CUT_TEXT => {
                let mut _padding = [0u8; 3];
                r.read_exact(&mut _padding)?;
                let len = read_u32(r)?;
                skip_bytes(r, u64::from(len))?;
            }
            other => {
                return Err(RfbError::Malformed(format!(
                    "expected FramebufferUpdate (0), got server message type {other}"
                )));
            }
        }
    }
}

/// Read and discard exactly `n` bytes.
fn skip_bytes<R: Read>(r: &mut R, n: u64) -> Result<()> {
    let skipped = std::io::copy(&mut r.take(n), &mut std::io::sink())?;
    if skipped != n {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok(())
}

/// Reject a rectangle that does not lie inside the framebuffer.
///
/// RFC 6143 §7.6.1 places every rectangle of an update inside the framebuffer
/// (the client advertises no `DesktopSize` pseudo-encoding, so the size never
/// changes). Checking the header up front keeps a hostile server from making
/// the client decode work it can never display: a few KiB of solid ZRLE tiles
/// can describe a 65535x65535 rectangle. (Many overlapping in-bounds
/// rectangles are bounded by [`MAX_UPDATE_AREA_FACTOR`] instead.)
fn check_rect_inside(header: &RectHeader, fb: &Framebuffer) -> Result<()> {
    let right = u32::from(header.x) + u32::from(header.width);
    let bottom = u32::from(header.y) + u32::from(header.height);
    if right > u32::from(fb.width) || bottom > u32::from(fb.height) {
        return Err(RfbError::Malformed(format!(
            "rectangle {}x{} at ({}, {}) lies outside the {}x{} framebuffer",
            header.width, header.height, header.x, header.y, fb.width, fb.height
        )));
    }
    Ok(())
}

/// The bytes per pixel of `pf`, or an error for a pixel size the decoders do
/// not handle (anything but 1 to 4 bytes).
fn checked_bytes_per_pixel(pf: &PixelFormat) -> Result<usize> {
    let bpp = pf.bytes_per_pixel();
    if bpp == 0 || bpp > 4 {
        return Err(RfbError::Malformed(format!(
            "unsupported bits_per_pixel {}",
            pf.bits_per_pixel
        )));
    }
    Ok(bpp)
}

/// Decode a single Raw-encoded rectangle into `fb`.
fn decode_raw_rect<R: Read>(
    r: &mut R,
    pf: &PixelFormat,
    header: &RectHeader,
    fb: &mut Framebuffer,
) -> Result<()> {
    let bpp = checked_bytes_per_pixel(pf)?;
    let mut row = vec![0u8; header.width as usize * bpp];
    for dy in 0..header.height {
        r.read_exact(&mut row)?;
        for (dx, chunk) in row.chunks_exact(bpp).enumerate() {
            let word = pf.assemble(chunk);
            let (red, green, blue) = pf.to_rgb(word);
            fb.put(
                header.x.wrapping_add(dx as u16),
                header.y.wrapping_add(dy),
                red,
                green,
                blue,
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Read a `u32`-length-prefixed UTF-8 string (used for names and reason texts).
fn read_string_u32<R: Read>(r: &mut R) -> Result<String> {
    let len = read_u32(r)? as usize;
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn protocol_version_roundtrip() {
        let mut buf = Vec::new();
        write_protocol_version(&mut buf, (3, 8)).unwrap();
        assert_eq!(&buf, b"RFB 003.008\n");
        let mut c = Cursor::new(buf);
        assert_eq!(read_protocol_version(&mut c).unwrap(), (3, 8));
    }

    #[test]
    fn protocol_version_rejects_garbage() {
        let mut c = Cursor::new(b"NOPE 003.008".to_vec());
        assert!(read_protocol_version(&mut c).is_err());
    }

    #[test]
    fn choose_version_caps_at_3_8_and_rejects_3_3() {
        assert_eq!(choose_protocol_version((3, 8)).unwrap(), (3, 8));
        assert_eq!(choose_protocol_version((3, 7)).unwrap(), (3, 7));
        // A hypothetical newer server: we still only speak 3.8.
        assert_eq!(choose_protocol_version((3, 9)).unwrap(), (3, 8));
        assert!(choose_protocol_version((3, 3)).is_err());
    }

    #[test]
    fn security_types_list_parsed() {
        let wire = [0x02u8, SECURITY_NONE, SECURITY_VNC_AUTH];
        let mut c = Cursor::new(wire.to_vec());
        assert_eq!(
            read_security_types(&mut c).unwrap(),
            vec![SECURITY_NONE, SECURITY_VNC_AUTH]
        );
    }

    #[test]
    fn security_types_zero_count_is_failure_with_reason() {
        // count=0, then u32 len=5, "hello"
        let mut wire = vec![0x00u8, 0, 0, 0, 5];
        wire.extend_from_slice(b"hello");
        let mut c = Cursor::new(wire);
        match read_security_types(&mut c) {
            Err(RfbError::SecurityHandshakeFailed(msg)) => assert_eq!(msg, "hello"),
            other => panic!("expected SecurityHandshakeFailed, got {other:?}"),
        }
    }

    #[test]
    fn select_security_prefers_none_without_password() {
        assert_eq!(
            select_security_type(&[SECURITY_NONE, SECURITY_VNC_AUTH], false).unwrap(),
            SECURITY_NONE
        );
        assert_eq!(
            select_security_type(&[SECURITY_NONE, SECURITY_VNC_AUTH], true).unwrap(),
            SECURITY_VNC_AUTH
        );
        assert!(select_security_type(&[99], false).is_err());
    }

    #[test]
    fn security_result_ok_and_fail() {
        let mut ok = Cursor::new(vec![0u8, 0, 0, 0]);
        assert!(read_security_result(&mut ok).is_ok());

        let mut wire = vec![0u8, 0, 0, 1]; // result = 1
        wire.extend_from_slice(&(4u32.to_be_bytes())); // reason len
        wire.extend_from_slice(b"nope");
        let mut c = Cursor::new(wire);
        match read_security_result(&mut c) {
            Err(RfbError::AuthFailed(m)) => assert_eq!(m, "nope"),
            other => panic!("expected AuthFailed, got {other:?}"),
        }
    }

    #[test]
    fn pixel_format_roundtrip() {
        let pf = PixelFormat::rgba_32();
        let mut buf = Vec::new();
        pf.write(&mut buf).unwrap();
        assert_eq!(buf.len(), 16);
        let mut c = Cursor::new(buf);
        assert_eq!(PixelFormat::read(&mut c).unwrap(), pf);
    }

    #[test]
    fn server_init_parsed() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&640u16.to_be_bytes());
        wire.extend_from_slice(&480u16.to_be_bytes());
        PixelFormat::rgba_32().write(&mut wire).unwrap();
        wire.extend_from_slice(&(3u32.to_be_bytes()));
        wire.extend_from_slice(b"vm1");
        let mut c = Cursor::new(wire);
        let si = read_server_init(&mut c).unwrap();
        assert_eq!(si.width, 640);
        assert_eq!(si.height, 480);
        assert_eq!(si.name, "vm1");
        assert_eq!(si.pixel_format, PixelFormat::rgba_32());
    }

    #[test]
    fn set_encodings_wire_shape() {
        let mut buf = Vec::new();
        write_set_encodings(&mut buf, &[Encoding::Raw]).unwrap();
        // type=2, pad=0, count=1 (u16 BE), encoding=0 (i32 BE)
        assert_eq!(buf, vec![2, 0, 0, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn client_encodings_advertise_zrle_then_raw() {
        let mut buf = Vec::new();
        write_set_encodings(&mut buf, &CLIENT_ENCODINGS).unwrap();
        // type=2, pad=0, count=2, ZRLE (16), then Raw (0), each i32 BE.
        assert_eq!(buf, vec![2, 0, 0, 2, 0, 0, 0, 16, 0, 0, 0, 0]);
    }

    #[test]
    fn encoding_from_wire_knows_raw_and_zrle_only() {
        assert_eq!(Encoding::from_wire(0), Some(Encoding::Raw));
        assert_eq!(Encoding::from_wire(16), Some(Encoding::Zrle));
        assert_eq!(Encoding::from_wire(7), None); // Tight
        assert_eq!(Encoding::from_wire(-223), None); // DesktopSize pseudo-encoding
    }

    #[test]
    fn framebuffer_update_request_wire_shape() {
        let mut buf = Vec::new();
        write_framebuffer_update_request(&mut buf, false, 0, 0, 2, 1).unwrap();
        assert_eq!(buf, vec![3, 0, 0, 0, 0, 0, 0, 2, 0, 1]);
    }

    #[test]
    fn pointer_event_wire_shape() {
        // Left button pressed at (100, 200): x=0x0064, y=0x00c8, big-endian.
        let mut buf = Vec::new();
        write_pointer_event(&mut buf, BUTTON_LEFT, 100, 200).unwrap();
        assert_eq!(buf, vec![5, 0x01, 0x00, 0x64, 0x00, 0xc8]);

        // Right button uses bit 2 (mask 0x04); a move (no buttons) is mask 0.
        let mut right = Vec::new();
        write_pointer_event(&mut right, BUTTON_RIGHT, 1, 2).unwrap();
        assert_eq!(right, vec![5, 0x04, 0x00, 0x01, 0x00, 0x02]);

        let mut middle = Vec::new();
        write_pointer_event(&mut middle, BUTTON_MIDDLE, 0, 0).unwrap();
        assert_eq!(middle, vec![5, 0x02, 0x00, 0x00, 0x00, 0x00]);

        let mut mv = Vec::new();
        write_pointer_event(&mut mv, 0, 300, 400).unwrap();
        assert_eq!(mv, vec![5, 0x00, 0x01, 0x2c, 0x01, 0x90]);
    }

    #[test]
    fn key_event_wire_shape() {
        // Key down, keysym 0x41 ('A'): down-flag=1, 2 pad bytes, keysym u32 BE.
        let mut down = Vec::new();
        write_key_event(&mut down, true, 0x41).unwrap();
        assert_eq!(down, vec![4, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x41]);

        // Key up of a high keysym (Return, 0xff0d): down-flag=0, big-endian keysym.
        let mut up = Vec::new();
        write_key_event(&mut up, false, 0xff0d).unwrap();
        assert_eq!(up, vec![4, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0x0d]);
    }

    /// Build a Raw FramebufferUpdate for a 2x2 image in the rgba_32 format
    /// (little-endian, memory order B,G,R,X) and check the decoded RGBA.
    #[test]
    fn raw_framebuffer_update_decodes_to_rgba() {
        let pf = PixelFormat::rgba_32();
        // Four pixels: red, green, blue, white.
        let pixels: [(u8, u8, u8); 4] = [(255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 255)];
        let mut wire = Vec::new();
        wire.push(0); // FramebufferUpdate
        wire.push(0); // padding
        wire.extend_from_slice(&1u16.to_be_bytes()); // 1 rectangle
        wire.extend_from_slice(&0u16.to_be_bytes()); // x
        wire.extend_from_slice(&0u16.to_be_bytes()); // y
        wire.extend_from_slice(&2u16.to_be_bytes()); // width
        wire.extend_from_slice(&2u16.to_be_bytes()); // height
        wire.extend_from_slice(&0i32.to_be_bytes()); // Raw
        for (r, g, b) in pixels {
            // rgba_32: word = R<<16 | G<<8 | B, little-endian bytes = B,G,R,0
            wire.extend_from_slice(&[b, g, r, 0]);
        }

        let mut fb = Framebuffer::new(2, 2);
        let mut c = Cursor::new(wire);
        let rects =
            FramebufferDecoder::new().read_framebuffer_update(&mut c, &pf, &mut fb).unwrap();
        assert_eq!(rects, 1);
        assert_eq!(
            fb.rgba,
            vec![
                255, 0, 0, 255, // red
                0, 255, 0, 255, // green
                0, 0, 255, 255, // blue
                255, 255, 255, 255, // white
            ]
        );
    }

    /// A 16-bit 565 format must scale channels up to 8 bits.
    #[test]
    fn raw_decode_16bit_565() {
        let pf = PixelFormat {
            bits_per_pixel: 16,
            depth: 16,
            big_endian: false,
            true_color: true,
            red_max: 31,
            green_max: 63,
            blue_max: 31,
            red_shift: 11,
            green_shift: 5,
            blue_shift: 0,
        };
        // Pure red at max: word = 31 << 11 = 0xF800, little-endian [0x00, 0xF8].
        let mut wire = Vec::new();
        wire.push(0);
        wire.push(0);
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&0u16.to_be_bytes());
        wire.extend_from_slice(&0u16.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&0i32.to_be_bytes());
        wire.extend_from_slice(&[0x00, 0xF8]);

        let mut fb = Framebuffer::new(1, 1);
        let mut c = Cursor::new(wire);
        FramebufferDecoder::new().read_framebuffer_update(&mut c, &pf, &mut fb).unwrap();
        assert_eq!(fb.rgba, vec![255, 0, 0, 255]);
    }

    /// A Raw rectangle reaching past the framebuffer is a protocol error too,
    /// not silently clipped (or wrapped to the left edge).
    #[test]
    fn raw_rect_outside_the_framebuffer_is_rejected() {
        let pf = PixelFormat::rgba_32();
        let mut wire = vec![0u8, 0];
        wire.extend_from_slice(&1u16.to_be_bytes());
        for v in [u16::MAX, 0, 2, 1] {
            wire.extend_from_slice(&v.to_be_bytes()); // x wraps past 65535
        }
        wire.extend_from_slice(&0i32.to_be_bytes()); // Raw
        wire.extend_from_slice(&[0u8; 8]);
        let mut fb = Framebuffer::new(2, 1);
        match FramebufferDecoder::new().read_framebuffer_update(
            &mut Cursor::new(wire),
            &pf,
            &mut fb,
        ) {
            Err(RfbError::Malformed(m)) => assert!(m.contains("outside"), "{m}"),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    /// A rectangle header: x, y, w, h, encoding.
    fn rect_header(wire: &mut Vec<u8>, x: u16, y: u16, w: u16, h: u16, encoding: i32) {
        for v in [x, y, w, h] {
            wire.extend_from_slice(&v.to_be_bytes());
        }
        wire.extend_from_slice(&encoding.to_be_bytes());
    }

    /// The decoder reports how many rectangles of the last update the server
    /// sent in each encoding, so a live run can show which one it chose.
    #[test]
    fn last_update_counts_rectangles_per_encoding() {
        use super::zrle::wire;
        let pf = PixelFormat::rgba_32();
        let mut dec = FramebufferDecoder::new();
        assert_eq!(dec.last_update_encodings(), UpdateEncodings::default());
        // A ZRLE rect at (0,0) and a Raw rect at (1,0) in one update.
        let mut msg = wire::update(&[(0, 0, 1, 1, wire::stored(true, &[1, 0, 0, 255]))]);
        msg[3] = 2;
        rect_header(&mut msg, 1, 0, 1, 1, 0);
        msg.extend_from_slice(&[0, 0, 255, 0]);
        let mut fb = Framebuffer::new(2, 1);
        dec.read_framebuffer_update(&mut Cursor::new(msg), &pf, &mut fb).unwrap();
        assert_eq!(
            dec.last_update_encodings(),
            UpdateEncodings { raw: 1, zrle: 1 }
        );
        // The next update replaces the counts rather than adding to them.
        let mut raw_only = vec![0u8, 0, 0, 1];
        rect_header(&mut raw_only, 0, 0, 2, 1, 0);
        raw_only.extend_from_slice(&[0u8; 8]);
        dec.read_framebuffer_update(&mut Cursor::new(raw_only), &pf, &mut fb).unwrap();
        assert_eq!(
            dec.last_update_encodings(),
            UpdateEncodings { raw: 1, zrle: 0 }
        );
        assert_eq!(
            UpdateEncodings { raw: 1, zrle: 2 }.to_string(),
            "ZRLE 2 rects, Raw 1 rects"
        );
    }

    /// RFC 6143 §7.6 lets a server send SetColourMapEntries (1), Bell (2) and
    /// ServerCutText (3, e.g. after a guest clipboard change) at any time; the
    /// update that follows them is still decoded.
    #[test]
    fn server_messages_before_the_update_are_skipped() {
        let mut wire = vec![2u8]; // Bell
        wire.extend_from_slice(&[3, 0, 0, 0]); // ServerCutText, 3 padding bytes
        wire.extend_from_slice(&5u32.to_be_bytes());
        wire.extend_from_slice(b"hello");
        wire.extend_from_slice(&[1, 0]); // SetColourMapEntries, padding
        wire.extend_from_slice(&0u16.to_be_bytes()); // first colour
        wire.extend_from_slice(&2u16.to_be_bytes()); // two colours, 6 bytes each
        wire.extend_from_slice(&[0xaa; 12]);
        wire.extend_from_slice(&[2u8]); // another Bell
        wire.extend_from_slice(&[0, 0, 0, 1]); // FramebufferUpdate, 1 rect
        rect_header(&mut wire, 0, 0, 1, 1, 0);
        wire.extend_from_slice(&[0x00, 0xff, 0x00, 0x00]); // green (B,G,R,X)
        let mut fb = Framebuffer::new(1, 1);
        let n = FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(wire), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(fb.rgba, vec![0, 255, 0, 255]);
    }

    /// A server message type the protocol does not define is an error.
    #[test]
    fn unknown_server_message_type_is_rejected() {
        let mut fb = Framebuffer::new(1, 1);
        match FramebufferDecoder::new().read_framebuffer_update(
            &mut Cursor::new(vec![9u8, 0, 0, 0]),
            &PixelFormat::rgba_32(),
            &mut fb,
        ) {
            Err(RfbError::Malformed(m)) => assert!(m.contains("message type 9"), "{m}"),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    /// One row past the bottom edge is rejected, as one column past the right
    /// edge is.
    #[test]
    fn rect_past_the_bottom_edge_is_rejected() {
        let mut wire = vec![0u8, 0, 0, 1];
        rect_header(&mut wire, 0, 1, 1, 1, 0);
        wire.extend_from_slice(&[0u8; 4]);
        let mut fb = Framebuffer::new(1, 1);
        match FramebufferDecoder::new().read_framebuffer_update(
            &mut Cursor::new(wire),
            &PixelFormat::rgba_32(),
            &mut fb,
        ) {
            Err(RfbError::Malformed(m)) => assert!(m.contains("outside"), "{m}"),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    /// The rectangles of one update may cover at most
    /// `MAX_UPDATE_AREA_FACTOR` framebuffers' worth of pixels: overlapping
    /// in-bounds rectangles must not let a server make one update unbounded.
    #[test]
    fn update_covering_too_many_framebuffers_is_rejected() {
        let pf = PixelFormat::rgba_32();
        let full_frame_raw = |n: u16| {
            let mut wire = vec![0u8, 0];
            wire.extend_from_slice(&n.to_be_bytes());
            for i in 0..n {
                rect_header(&mut wire, 0, 0, 2, 1, 0);
                // Pixel colour = rect index, in the blue channel.
                wire.extend_from_slice(&[i as u8, 0, 0, 0, i as u8, 0, 0, 0]);
            }
            wire
        };
        // Exactly the cap: accepted, and the last rectangle wins.
        let mut fb = Framebuffer::new(2, 1);
        let n = MAX_UPDATE_AREA_FACTOR as u16;
        FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(full_frame_raw(n)), &pf, &mut fb)
            .unwrap();
        let last = (n - 1) as u8;
        assert_eq!(fb.rgba, vec![0, 0, last, 255, 0, 0, last, 255]);
        // One more full-frame rectangle: rejected from its header.
        let mut fb = Framebuffer::new(2, 1);
        match FramebufferDecoder::new().read_framebuffer_update(
            &mut Cursor::new(full_frame_raw(n + 1)),
            &pf,
            &mut fb,
        ) {
            Err(RfbError::Malformed(m)) => assert!(m.contains("framebuffers"), "{m}"),
            other => panic!("expected Malformed, got {other:?}"),
        }
    }

    /// An encoding the client never advertised is reported as such, even when
    /// its x/y/w/h are not a region (a `DesktopSize` pseudo-rectangle carries
    /// the new size in w/h).
    #[test]
    fn unadvertised_pseudo_encoding_reported_before_bounds() {
        let mut wire = vec![0u8, 0, 0, 1];
        rect_header(&mut wire, 0, 0, 1024, 768, -223);
        let mut fb = Framebuffer::new(1, 1);
        match FramebufferDecoder::new().read_framebuffer_update(
            &mut Cursor::new(wire),
            &PixelFormat::rgba_32(),
            &mut fb,
        ) {
            Err(RfbError::UnsupportedEncoding(-223)) => {}
            other => panic!("expected UnsupportedEncoding(-223), got {other:?}"),
        }
    }

    #[test]
    fn unsupported_encoding_is_rejected() {
        let pf = PixelFormat::rgba_32();
        let mut wire = Vec::new();
        wire.push(0);
        wire.push(0);
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&0u16.to_be_bytes());
        wire.extend_from_slice(&0u16.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&1u16.to_be_bytes());
        wire.extend_from_slice(&7i32.to_be_bytes()); // Tight — not decoded
        let mut fb = Framebuffer::new(1, 1);
        let mut c = Cursor::new(wire);
        match FramebufferDecoder::new().read_framebuffer_update(&mut c, &pf, &mut fb) {
            Err(RfbError::UnsupportedEncoding(7)) => {}
            other => panic!("expected UnsupportedEncoding(7), got {other:?}"),
        }
    }
}
