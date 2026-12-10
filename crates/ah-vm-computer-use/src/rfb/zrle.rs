// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZRLE (Zlib Run-Length Encoding, encoding number 16) rectangle decoding.
//!
//! Reference: RFC 6143 §7.7.6, <https://www.rfc-editor.org/rfc/rfc6143#section-7.7.6>.
//!
//! A ZRLE rectangle on the wire is a `u32` length followed by that many bytes
//! of zlib data. All ZRLE rectangles of one connection share **a single zlib
//! stream**: the server never resets its compressor, so the decompressor's
//! state (window and bit position) carries over from one rectangle to the
//! next, and from one `FramebufferUpdate` to the next. [`ZrleDecoder`] owns
//! that state, so one decoder must see every ZRLE rectangle of a connection,
//! in order.
//!
//! The decompressed data is the rectangle cut into 64x64 tiles, left to right
//! then top to bottom (the last column and row of tiles are narrower or
//! shorter). Each tile starts with a subencoding byte:
//!
//! | subencoding | meaning                                                   |
//! | ----------- | --------------------------------------------------------- |
//! | 0           | raw: `width * height` CPIXELs                             |
//! | 1           | solid: one CPIXEL fills the tile                          |
//! | 2..=16      | packed palette of that many CPIXELs, then packed indices  |
//! | 17..=127    | unused (a protocol error)                                 |
//! | 128         | plain RLE: (CPIXEL, run length) pairs                     |
//! | 129         | unused (a protocol error)                                 |
//! | 130..=255   | palette RLE: palette of `subencoding - 128` CPIXELs, runs |
//!
//! The decompressed bytes are read tile by tile straight out of the inflater,
//! so a rectangle never needs a buffer the size of its compressed or
//! decompressed data: a hostile length cannot make the client allocate it.

use super::io::{read_u8, read_u32};
use super::{Framebuffer, PixelFormat, RectHeader};
use crate::error::{Result, RfbError};
use flate2::{Decompress, FlushDecompress, Status};
use std::io::{self, Read};

/// Side of a ZRLE tile in pixels (RFC 6143 §7.7.6).
const TILE_SIZE: u16 = 64;

/// The decoder state for the ZRLE rectangles of one connection: the zlib
/// stream that spans all of them.
#[derive(Debug)]
pub(super) struct ZrleDecoder {
    inflate: Decompress,
}

impl ZrleDecoder {
    /// A decoder at the start of a connection's ZRLE zlib stream.
    pub(super) fn new() -> Self {
        ZrleDecoder {
            // `true`: the stream carries the two-byte zlib header (RFC 1950),
            // which the server sends once, at the start of its first ZRLE
            // rectangle.
            inflate: Decompress::new(true),
        }
    }

    /// Decode one ZRLE rectangle (its `u32` length, then its zlib data) from
    /// `r` into `fb`, with pixels in the format `pf`.
    ///
    /// Every compressed byte of the rectangle is fed to the inflater, even
    /// those after the last tile (a server's `Z_SYNC_FLUSH` marker), so the
    /// RFB stream and the zlib stream both stay in step for the next
    /// rectangle. Decompressed data left over once the tiles are complete is a
    /// protocol error.
    pub(super) fn decode_rect<R: Read>(
        &mut self,
        r: &mut R,
        pf: &PixelFormat,
        header: &RectHeader,
        fb: &mut Framebuffer,
    ) -> Result<()> {
        let cpixel = CPixel::for_format(pf)?;
        let compressed_len = read_u32(r)?;
        let mut tiles = Inflater::new(r.take(u64::from(compressed_len)), &mut self.inflate);
        let mut tile = TileDecoder {
            cpixel,
            pf,
            pixels: Vec::with_capacity(usize::from(TILE_SIZE) * usize::from(TILE_SIZE)),
        };
        for ty in (0..header.height).step_by(usize::from(TILE_SIZE)) {
            let th = TILE_SIZE.min(header.height - ty);
            for tx in (0..header.width).step_by(usize::from(TILE_SIZE)) {
                let tw = TILE_SIZE.min(header.width - tx);
                tile.decode(&mut tiles, tw, th)?;
                tile.paint(fb, header.x.wrapping_add(tx), header.y.wrapping_add(ty), tw);
            }
        }
        tiles.finish()
    }
}

/// How a CPIXEL ("compressed pixel", RFC 6143 §7.7.6) sits inside a wire
/// pixel of the connection's pixel format.
///
/// A CPIXEL is the whole pixel, except for a true-colour 32 bpp format of
/// depth 24 or less whose colour bits all fit in the three least significant
/// bytes or the three most significant bytes: then it is just those three
/// bytes, in the format's byte order. Where the colour fits on the side the
/// byte order sends first (or fits both sides), the CPIXEL is the pixel's
/// first three wire bytes, otherwise its last three; TigerVNC's ZRLE codec
/// makes the same choice
/// (<https://github.com/TigerVNC/tigervnc/blob/master/common/rfb/ZRLEDecoder.cxx>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CPixel {
    /// Bytes of one CPIXEL on the wire.
    len: usize,
    /// Where those bytes start inside the full wire pixel (0, or 1 when the
    /// CPIXEL is the last three of four bytes).
    offset: usize,
    /// Bytes of the full wire pixel.
    pixel_len: usize,
}

impl CPixel {
    fn for_format(pf: &PixelFormat) -> Result<Self> {
        let pixel_len = super::checked_bytes_per_pixel(pf)?;
        let whole = CPixel {
            len: pixel_len,
            offset: 0,
            pixel_len,
        };
        if !(pf.true_color && pf.bits_per_pixel == 32 && pf.depth <= 24) {
            return Ok(whole);
        }
        // A shift past 63 cannot describe a 32-bit pixel; saturating keeps the
        // check from overflowing and makes such a format "fits neither".
        let place =
            |max: u16, shift: u8| u64::from(max).checked_shl(u32::from(shift)).unwrap_or(u64::MAX);
        let colour_bits = place(pf.red_max, pf.red_shift)
            | place(pf.green_max, pf.green_shift)
            | place(pf.blue_max, pf.blue_shift);
        let fits_low = colour_bits < 1 << 24;
        let fits_high = colour_bits & 0xff == 0 && colour_bits < 1 << 32;
        let first_three = (fits_low && !pf.big_endian) || (fits_high && pf.big_endian);
        let last_three = (fits_low && pf.big_endian) || (fits_high && !pf.big_endian);
        Ok(if first_three {
            CPixel {
                len: 3,
                offset: 0,
                pixel_len,
            }
        } else if last_three {
            CPixel {
                len: 3,
                offset: 1,
                pixel_len,
            }
        } else {
            whole
        })
    }

    /// Read one CPIXEL and decode it to 8-bit `(r, g, b)`.
    fn read<R: Read>(&self, r: &mut R, pf: &PixelFormat) -> Result<(u8, u8, u8)> {
        let mut pixel = [0u8; 4];
        r.read_exact(&mut pixel[self.offset..self.offset + self.len])?;
        Ok(pf.to_rgb(pf.assemble(&pixel[..self.pixel_len])))
    }
}

/// Decodes one tile at a time into `pixels` (row-major `(r, g, b)`), reusing
/// the buffer from tile to tile.
struct TileDecoder<'a> {
    cpixel: CPixel,
    pf: &'a PixelFormat,
    pixels: Vec<(u8, u8, u8)>,
}

impl TileDecoder<'_> {
    /// Read one `tw x th` tile (subencoding byte and its data) from `z`.
    fn decode<R: Read>(&mut self, z: &mut R, tw: u16, th: u16) -> Result<()> {
        let area = usize::from(tw) * usize::from(th);
        self.pixels.clear();
        let subencoding = read_u8(z)?;
        match subencoding {
            // Raw: `area` CPIXELs.
            0 => {
                for _ in 0..area {
                    let px = self.cpixel.read(z, self.pf)?;
                    self.pixels.push(px);
                }
            }
            // Solid: one CPIXEL for the whole tile.
            1 => {
                let px = self.cpixel.read(z, self.pf)?;
                self.pixels.resize(area, px);
            }
            // Packed palette: indices of 1, 2 or 4 bits, most significant bits
            // first, each row starting on a byte boundary.
            2..=16 => {
                let palette = self.read_palette(z, subencoding)?;
                let bits: usize = match subencoding {
                    2 => 1,
                    3 | 4 => 2,
                    _ => 4,
                };
                let mut row = vec![0u8; (usize::from(tw) * bits).div_ceil(8)];
                let mask = (1u8 << bits) - 1;
                for _ in 0..th {
                    z.read_exact(&mut row)?;
                    for x in 0..usize::from(tw) {
                        let bit = x * bits;
                        let shift = 8 - bits - bit % 8;
                        let index = (row[bit / 8] >> shift) & mask;
                        self.pixels.push(palette_entry(&palette, index)?);
                    }
                }
            }
            // Plain RLE: (CPIXEL, run length) pairs until the tile is full.
            128 => {
                while self.pixels.len() < area {
                    let px = self.cpixel.read(z, self.pf)?;
                    let run = read_run_length(z, area - self.pixels.len())?;
                    self.pixels.resize(self.pixels.len() + run, px);
                }
            }
            // Palette RLE: an index byte; with its top bit set, a run length
            // follows, otherwise the index is a single pixel.
            130..=255 => {
                let palette = self.read_palette(z, subencoding - 128)?;
                while self.pixels.len() < area {
                    let byte = read_u8(z)?;
                    let px = palette_entry(&palette, byte & 0x7f)?;
                    let run = if byte & 0x80 == 0 {
                        1
                    } else {
                        read_run_length(z, area - self.pixels.len())?
                    };
                    self.pixels.resize(self.pixels.len() + run, px);
                }
            }
            17..=127 | 129 => {
                return Err(RfbError::Malformed(format!(
                    "unused ZRLE subencoding {subencoding}"
                )));
            }
        }
        Ok(())
    }

    fn read_palette<R: Read>(&self, z: &mut R, size: u8) -> Result<Vec<(u8, u8, u8)>> {
        (0..size).map(|_| self.cpixel.read(z, self.pf)).collect()
    }

    /// Paint the decoded tile, `tw` pixels wide, with its top-left at `(x, y)`.
    fn paint(&self, fb: &mut Framebuffer, x: u16, y: u16, tw: u16) {
        for (i, &(r, g, b)) in self.pixels.iter().enumerate() {
            let dx = (i % usize::from(tw)) as u16;
            let dy = (i / usize::from(tw)) as u16;
            fb.put(x.wrapping_add(dx), y.wrapping_add(dy), r, g, b);
        }
    }
}

fn palette_entry(palette: &[(u8, u8, u8)], index: u8) -> Result<(u8, u8, u8)> {
    palette.get(usize::from(index)).copied().ok_or_else(|| {
        RfbError::Malformed(format!(
            "ZRLE palette index {index} outside a palette of {}",
            palette.len()
        ))
    })
}

/// Read a ZRLE run length: bytes summed plus one, where each byte of 255 means
/// another byte follows. A run longer than `remaining` (the pixels left in the
/// tile) is an error, raised as soon as the sum passes it, so a chain of 255
/// bytes cannot keep the decoder reading.
fn read_run_length<R: Read>(z: &mut R, remaining: usize) -> Result<usize> {
    let mut run = 1usize;
    loop {
        let byte = read_u8(z)?;
        run += usize::from(byte);
        if run > remaining {
            return Err(RfbError::Malformed(format!(
                "ZRLE run of at least {run} pixels overflows the {remaining} left in its tile"
            )));
        }
        if byte != 255 {
            return Ok(run);
        }
    }
}

/// A [`Read`] of the decompressed bytes of one rectangle: it feeds the
/// rectangle's compressed bytes (`src`, already limited to the rectangle's
/// length) through the connection's inflater in fixed-size chunks.
struct Inflater<'a, R: Read> {
    src: R,
    inflate: &'a mut Decompress,
    buf: Box<[u8]>,
    start: usize,
    end: usize,
    src_done: bool,
}

/// Compressed bytes read from the socket per inflater call.
const INFLATE_CHUNK: usize = 16 * 1024;

impl<'a, R: Read> Inflater<'a, R> {
    fn new(src: R, inflate: &'a mut Decompress) -> Self {
        Inflater {
            src,
            inflate,
            buf: vec![0u8; INFLATE_CHUNK].into_boxed_slice(),
            start: 0,
            end: 0,
            src_done: false,
        }
    }

    /// Consume the rest of the rectangle's compressed bytes. They may only
    /// carry zlib bookkeeping (a sync-flush marker); any further decompressed
    /// byte is data beyond the rectangle's tiles.
    fn finish(mut self) -> Result<()> {
        let mut scratch = [0u8; 64];
        let extra = self.read(&mut scratch)?;
        if extra > 0 {
            return Err(RfbError::Malformed(format!(
                "ZRLE rectangle carries decompressed data beyond its tiles ({extra}+ bytes)"
            )));
        }
        // After a zlib stream end the inflater takes no more input; skip any
        // remaining compressed bytes so the RFB stream stays in step.
        io::copy(&mut self.src, &mut io::sink())?;
        Ok(())
    }
}

impl<R: Read> Read for Inflater<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.start == self.end && !self.src_done {
                let n = self.src.read(&mut self.buf)?;
                self.start = 0;
                self.end = n;
                self.src_done = n == 0;
            }
            let (in_before, out_before) = (self.inflate.total_in(), self.inflate.total_out());
            let status = self
                .inflate
                .decompress(&self.buf[self.start..self.end], out, FlushDecompress::None)
                .map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("ZRLE zlib stream: {e}"))
                })?;
            // Both deltas are bounded by the slice lengths passed in.
            let consumed = (self.inflate.total_in() - in_before) as usize;
            let produced = (self.inflate.total_out() - out_before) as usize;
            self.start += consumed;
            if produced > 0 {
                return Ok(produced);
            }
            if status == Status::StreamEnd || (self.src_done && self.start == self.end) {
                return Ok(0);
            }
            if consumed == 0 && self.start < self.end {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ZRLE zlib stream made no progress",
                ));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod wire {
    //! Builders for synthetic ZRLE wire bytes, shared by the codec and client
    //! tests. They are independent of the decoder under test: zlib data is
    //! written by hand as *stored* (uncompressed) deflate blocks (RFC 1951
    //! §3.2.4), so each test's bytes can be read off the test itself.

    /// The two-byte zlib header (RFC 1950 §2.2): deflate with a 32 KiB window
    /// (`CMF = 0x78`), no preset dictionary, `FCHECK` making `0x7801`
    /// divisible by 31.
    pub(crate) const ZLIB_HEADER: [u8; 2] = [0x78, 0x01];

    /// `data` as non-final stored deflate blocks, preceded by the zlib header
    /// when `first` (the start of the connection's stream). Empty `data` gives
    /// one empty stored block, which is exactly what a zlib `Z_SYNC_FLUSH`
    /// with no pending input emits.
    pub(crate) fn stored(first: bool, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if first {
            out.extend_from_slice(&ZLIB_HEADER);
        }
        let mut push_block = |chunk: &[u8]| {
            // BFINAL = 0, BTYPE = 00 (stored); the rest of the byte is padding.
            out.push(0x00);
            let len = chunk.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        };
        if data.is_empty() {
            push_block(&[]);
        }
        for chunk in data.chunks(usize::from(u16::MAX)) {
            push_block(chunk);
        }
        out
    }

    /// A `FramebufferUpdate` whose rectangles are `(x, y, w, h, zlib bytes)`,
    /// each tagged ZRLE (16) with its `u32` length prefix.
    pub(crate) fn update(rects: &[(u16, u16, u16, u16, Vec<u8>)]) -> Vec<u8> {
        let mut msg = vec![0u8, 0u8]; // FramebufferUpdate, padding
        msg.extend_from_slice(&(rects.len() as u16).to_be_bytes());
        for (x, y, w, h, zlib) in rects {
            msg.extend_from_slice(&x.to_be_bytes());
            msg.extend_from_slice(&y.to_be_bytes());
            msg.extend_from_slice(&w.to_be_bytes());
            msg.extend_from_slice(&h.to_be_bytes());
            msg.extend_from_slice(&16i32.to_be_bytes());
            msg.extend_from_slice(&(zlib.len() as u32).to_be_bytes());
            msg.extend_from_slice(zlib);
        }
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::wire;
    use crate::error::RfbError;
    use crate::rfb::{Framebuffer, FramebufferDecoder, PixelFormat};
    use std::io::{Cursor, ErrorKind};

    // CPIXELs in the client's rgba_32 format (LE, R/G/B at shifts 16/8/0):
    // the three least significant bytes of the pixel word, in wire (LE)
    // order, i.e. B, G, R.
    const RED: [u8; 3] = [0x00, 0x00, 0xff];
    const GREEN: [u8; 3] = [0x00, 0xff, 0x00];
    const BLUE: [u8; 3] = [0xff, 0x00, 0x00];
    const WHITE: [u8; 3] = [0xff, 0xff, 0xff];

    // The same colours as decoded RGBA.
    const R: [u8; 4] = [255, 0, 0, 255];
    const G: [u8; 4] = [0, 255, 0, 255];
    const B: [u8; 4] = [0, 0, 255, 255];
    const W: [u8; 4] = [255, 255, 255, 255];
    const K: [u8; 4] = [0, 0, 0, 255]; // untouched (opaque black)

    /// Concatenate tile bytes.
    fn cat(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    /// Expected RGBA for a row-major list of pixels.
    fn rgba(pixels: &[[u8; 4]]) -> Vec<u8> {
        pixels.concat()
    }

    /// Decode one update with a fresh decoder into a `w x h` framebuffer.
    fn decode(pf: &PixelFormat, w: u16, h: u16, msg: Vec<u8>) -> crate::Result<Framebuffer> {
        let mut fb = Framebuffer::new(w, h);
        let mut dec = FramebufferDecoder::new();
        let n = dec.read_framebuffer_update(&mut Cursor::new(msg), pf, &mut fb)?;
        assert_eq!(n, 1, "one rectangle in every single-rect test update");
        Ok(fb)
    }

    /// A single ZRLE rect at `(x, y)` of size `w x h` whose decompressed tile
    /// data is `tiles`, as the first rectangle of a connection.
    fn one_rect(x: u16, y: u16, w: u16, h: u16, tiles: &[u8]) -> Vec<u8> {
        wire::update(&[(x, y, w, h, wire::stored(true, tiles))])
    }

    #[test]
    fn zrle_solid_tile_fills_rect_at_offset() {
        // A 2x2 rect at (1, 1) of a 3x3 framebuffer: subencoding 1 + one CPIXEL.
        let msg = one_rect(1, 1, 2, 2, &cat(&[&[1], &RED]));
        let fb = decode(&PixelFormat::rgba_32(), 3, 3, msg).unwrap();
        assert_eq!(fb.rgba, rgba(&[K, K, K, K, R, R, K, R, R]));
    }

    #[test]
    fn zrle_raw_tile_decodes_three_byte_cpixels() {
        // Subencoding 0: four CPIXELs, row-major.
        let msg = one_rect(0, 0, 2, 2, &cat(&[&[0], &RED, &GREEN, &BLUE, &WHITE]));
        let fb = decode(&PixelFormat::rgba_32(), 2, 2, msg).unwrap();
        assert_eq!(fb.rgba, rgba(&[R, G, B, W]));
    }

    #[test]
    fn zrle_packed_palette_one_bit_pads_each_row() {
        // Subencoding 2: palette [RED, BLUE], 1 bit per index, MSB first, each
        // row padded to a byte. 3x2: row 0 = 1,0,1 -> 0b101_00000; row 1 =
        // 0,1,1 -> 0b011_00000.
        let msg = one_rect(0, 0, 3, 2, &cat(&[&[2], &RED, &BLUE, &[0xa0, 0x60]]));
        let fb = decode(&PixelFormat::rgba_32(), 3, 2, msg).unwrap();
        assert_eq!(fb.rgba, rgba(&[B, R, B, R, B, B]));
    }

    #[test]
    fn zrle_packed_palette_two_bit_indices() {
        // Subencoding 3: palette [RED, GREEN, BLUE], 2 bits per index.
        // 3x1 = 2,1,0 -> 0b10_01_00_00.
        let msg = one_rect(0, 0, 3, 1, &cat(&[&[3], &RED, &GREEN, &BLUE, &[0x90]]));
        let fb = decode(&PixelFormat::rgba_32(), 3, 1, msg).unwrap();
        assert_eq!(fb.rgba, rgba(&[B, G, R]));
    }

    #[test]
    fn zrle_packed_palette_four_bit_indices() {
        // Subencoding 5: five-entry palette, 4 bits per index.
        // 3x1 = 4,0,3 -> 0x40, 0x30 (the second nibble of byte 2 is padding).
        let tiles = cat(&[&[5], &RED, &GREEN, &BLUE, &GREEN, &WHITE, &[0x40, 0x30]]);
        let fb = decode(&PixelFormat::rgba_32(), 3, 1, one_rect(0, 0, 3, 1, &tiles)).unwrap();
        assert_eq!(fb.rgba, rgba(&[W, R, G]));
    }

    #[test]
    fn zrle_plain_rle_run_lengths_continue_past_255() {
        // Subencoding 128 over a 20x20 tile (400 pixels): RED x 300 (run bytes
        // 255, 44: 255 + 44 + 1), then GREEN x 100 (run byte 99).
        let tiles = cat(&[&[128], &RED, &[255, 44], &GREEN, &[99]]);
        let fb = decode(
            &PixelFormat::rgba_32(),
            20,
            20,
            one_rect(0, 0, 20, 20, &tiles),
        )
        .unwrap();
        let mut expected = Vec::new();
        for _ in 0..300 {
            expected.extend_from_slice(&R);
        }
        for _ in 0..100 {
            expected.extend_from_slice(&G);
        }
        assert_eq!(fb.rgba, expected);
        // Pixel 299 is the last of row 14; pixel 300 starts row 15.
        assert_eq!(&fb.rgba[(14 * 20 + 19) * 4..][..4], &R);
        assert_eq!(&fb.rgba[(15 * 20) * 4..][..4], &G);
    }

    #[test]
    fn zrle_palette_rle_mixes_single_pixels_and_runs() {
        // Subencoding 130: palette [RED, GREEN]. 5x1 = index 0 alone (0x00),
        // index 1 run of 3 (0x81, 3 - 1), index 0 alone.
        let tiles = cat(&[&[130], &RED, &GREEN, &[0x00, 0x81, 2, 0x00]]);
        let fb = decode(&PixelFormat::rgba_32(), 5, 1, one_rect(0, 0, 5, 1, &tiles)).unwrap();
        assert_eq!(fb.rgba, rgba(&[R, G, G, G, R]));
    }

    #[test]
    fn zrle_tiles_are_64x64_left_to_right_then_top_to_bottom() {
        // A 65x65 rect is four tiles: 64x64, 1x64, 64x1, 1x1, in that order.
        let tiles = cat(&[&[1], &RED, &[1], &GREEN, &[1], &BLUE, &[1], &WHITE]);
        let fb = decode(
            &PixelFormat::rgba_32(),
            65,
            65,
            one_rect(0, 0, 65, 65, &tiles),
        )
        .unwrap();
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * 65 + x) * 4;
            fb.rgba[i..i + 4].try_into().unwrap()
        };
        assert_eq!(px(0, 0), R);
        assert_eq!(px(63, 63), R);
        assert_eq!(px(64, 0), G);
        assert_eq!(px(64, 63), G);
        assert_eq!(px(0, 64), B);
        assert_eq!(px(63, 64), B);
        assert_eq!(px(64, 64), W);
        let count = |c: [u8; 4]| fb.rgba.chunks_exact(4).filter(|p| *p == c).count();
        assert_eq!(
            (count(R), count(G), count(B), count(W)),
            (64 * 64, 64, 64, 1)
        );
    }

    /// The zlib stream spans rectangles and updates: only the first rectangle
    /// of the connection carries the zlib header, and a real compressor's
    /// later output refers back to bytes it sent in earlier rectangles.
    #[test]
    fn zrle_zlib_stream_persists_across_rects_and_updates() {
        use flate2::{Compress, Compression, FlushCompress};

        // An 8x8 raw tile of distinct pixels, sent twice at different places.
        let mut raw_tile = vec![0u8];
        let mut expected_tile = Vec::new();
        for i in 0..64u8 {
            let (r, g, b) = (i * 4, 255 - i * 4, i ^ 0x5a);
            raw_tile.extend_from_slice(&[b, g, r]);
            expected_tile.push([r, g, b, 255]);
        }
        let mut z = Compress::new(Compression::best(), true);
        let mut compress = |data: &[u8]| {
            let mut out = Vec::with_capacity(data.len() + 64);
            let before = z.total_in();
            z.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
            assert_eq!(
                z.total_in() - before,
                data.len() as u64,
                "all input consumed"
            );
            out
        };
        let first = compress(&raw_tile);
        let second = compress(&raw_tile);
        // The repeat compresses to a back-reference into the first rect's data.
        assert!(second.len() < raw_tile.len() / 4, "{} bytes", second.len());

        let pf = PixelFormat::rgba_32();
        let mut fb = Framebuffer::new(8, 16);
        let mut dec = FramebufferDecoder::new();
        let msg1 = wire::update(&[(0, 0, 8, 8, first)]);
        dec.read_framebuffer_update(&mut Cursor::new(msg1), &pf, &mut fb).unwrap();
        let msg2 = wire::update(&[(0, 8, 8, 8, second.clone())]);
        dec.read_framebuffer_update(&mut Cursor::new(msg2), &pf, &mut fb).unwrap();
        let expected: Vec<u8> = [expected_tile.concat(), expected_tile.concat()].concat();
        assert_eq!(fb.rgba, expected);

        // Negative control: the second rectangle alone, given to a decoder that
        // has not seen the first, cannot be decoded.
        let msg2_alone = wire::update(&[(0, 8, 8, 8, second)]);
        assert!(decode(&pf, 8, 16, msg2_alone).is_err());
    }

    #[test]
    fn zrle_two_rects_in_one_update_share_the_stream() {
        // Hand-built: the second rect's stored block carries no zlib header.
        let msg = wire::update(&[
            (0, 0, 1, 1, wire::stored(true, &cat(&[&[1], &RED]))),
            (1, 0, 1, 1, wire::stored(false, &cat(&[&[1], &BLUE]))),
        ]);
        let mut fb = Framebuffer::new(2, 1);
        let n = FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(msg), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(n, 2);
        assert_eq!(fb.rgba, rgba(&[R, B]));
    }

    #[test]
    fn zrle_sync_flush_marker_after_tiles_is_consumed() {
        // A server's Z_SYNC_FLUSH ends each rect with an empty stored block;
        // the decoder must consume it, so the next rect starts in sync.
        let mut first = wire::stored(true, &cat(&[&[1], &GREEN]));
        first.extend_from_slice(&wire::stored(false, &[]));
        let msg = wire::update(&[
            (0, 0, 1, 1, first),
            (1, 0, 1, 1, wire::stored(false, &cat(&[&[1], &WHITE]))),
        ]);
        let mut fb = Framebuffer::new(2, 1);
        FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(msg), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(fb.rgba, rgba(&[G, W]));
    }

    /// The tiles can end long before the rectangle's compressed bytes do (here
    /// 10,000 empty stored blocks, 50,000 bytes, several times what the decoder
    /// reads per chunk). All of them must be consumed, or the Raw rectangle
    /// after it is read from the wrong offset.
    #[test]
    fn zrle_consumes_all_compressed_bytes_past_the_tiles() {
        let mut zlib = wire::stored(true, &cat(&[&[1], &WHITE]));
        for _ in 0..10_000 {
            zlib.extend_from_slice(&wire::stored(false, &[]));
        }
        assert!(zlib.len() > 2 * super::INFLATE_CHUNK);
        let mut msg = wire::update(&[(0, 0, 1, 1, zlib)]);
        msg[3] = 2; // two rectangles
        for v in [1u16, 0, 1, 1] {
            msg.extend_from_slice(&v.to_be_bytes()); // x, y, w, h
        }
        msg.extend_from_slice(&0i32.to_be_bytes()); // Raw
        msg.extend_from_slice(&[0x00, 0xff, 0x00, 0x00]); // green (B,G,R,X)
        let mut fb = Framebuffer::new(2, 1);
        FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(msg), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(fb.rgba, rgba(&[W, G]));
    }

    /// Bytes after the end of a finished zlib stream (final block and Adler-32
    /// trailer) still belong to the rectangle and must be skipped, so the Raw
    /// rectangle after it is read from the right offset. There are more of
    /// them than the decoder reads per chunk, so some are still unread on the
    /// wire when the stream ends.
    #[test]
    fn zrle_skips_compressed_bytes_after_the_zlib_stream_end() {
        // Adler-32 (RFC 1950 §8.2), written out here so the trailer does not
        // come from the code under test.
        fn adler32(data: &[u8]) -> u32 {
            let (mut a, mut b) = (1u32, 0u32);
            for &d in data {
                a = (a + u32::from(d)) % 65521;
                b = (b + a) % 65521;
            }
            (b << 16) | a
        }
        let tile = cat(&[&[1], &RED]);
        let mut zlib = wire::ZLIB_HEADER.to_vec();
        zlib.push(0x01); // BFINAL = 1, BTYPE = 00 (stored)
        zlib.extend_from_slice(&(tile.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(tile.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(&tile);
        zlib.extend_from_slice(&adler32(&tile).to_be_bytes());
        // Past the stream end; the inflater takes no more input after it.
        zlib.extend(std::iter::repeat_n(0xa5u8, 3 * super::INFLATE_CHUNK));
        let mut msg = wire::update(&[(0, 0, 1, 1, zlib)]);
        msg[3] = 2; // two rectangles
        for v in [1u16, 0, 1, 1] {
            msg.extend_from_slice(&v.to_be_bytes()); // x, y, w, h
        }
        msg.extend_from_slice(&0i32.to_be_bytes()); // Raw
        msg.extend_from_slice(&[0xff, 0x00, 0x00, 0x00]); // blue (B,G,R,X)
        let mut fb = Framebuffer::new(2, 1);
        FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(msg), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(fb.rgba, rgba(&[R, B]));
    }

    /// A rectangle must lie inside the framebuffer (RFC 6143 §7.6.1). Without
    /// this check a few KiB of solid ZRLE tiles describing a 65535x65535
    /// rectangle would keep the client painting for minutes.
    #[test]
    fn zrle_rect_outside_the_framebuffer_is_rejected_before_decoding() {
        // 65535x65535 of solid tiles would be 1024 * 1024 tiles; the check must
        // fire on the header, before any tile is read (no tile data is sent).
        let msg = wire::update(&[(0, 0, u16::MAX, u16::MAX, wire::stored(true, &[]))]);
        expect_malformed(decode(&PixelFormat::rgba_32(), 1, 1, msg), "outside");
        // One pixel past the right edge, and a position that would wrap.
        let msg = one_rect(1, 0, 2, 1, &cat(&[&[1], &RED]));
        expect_malformed(decode(&PixelFormat::rgba_32(), 2, 1, msg), "outside");
        let msg = one_rect(u16::MAX, 0, 2, 1, &cat(&[&[1], &RED]));
        expect_malformed(decode(&PixelFormat::rgba_32(), 2, 1, msg), "outside");
    }

    /// Big-endian 32 bpp with the colour in the low three bytes: the CPIXEL is
    /// the last three wire bytes, R, G, B.
    #[test]
    fn zrle_cpixel_big_endian_low_three_bytes() {
        let pf = PixelFormat {
            big_endian: true,
            ..PixelFormat::rgba_32()
        };
        let msg = one_rect(0, 0, 2, 1, &[0, 0x11, 0x22, 0x33, 0xff, 0x00, 0x80]);
        let fb = decode(&pf, 2, 1, msg).unwrap();
        assert_eq!(fb.rgba, vec![0x11, 0x22, 0x33, 255, 0xff, 0x00, 0x80, 255]);
    }

    /// Colour in the high three bytes (shifts 24/16/8): the CPIXEL is the three
    /// most significant bytes, in the format's byte order.
    #[test]
    fn zrle_cpixel_high_three_bytes_both_endiannesses() {
        let high = PixelFormat {
            red_shift: 24,
            green_shift: 16,
            blue_shift: 8,
            ..PixelFormat::rgba_32()
        };
        // Little-endian: word 0x11223300 is wire 00 33 22 11; CPIXEL 33 22 11.
        let fb = decode(&high, 1, 1, one_rect(0, 0, 1, 1, &[1, 0x33, 0x22, 0x11])).unwrap();
        assert_eq!(fb.rgba, vec![0x11, 0x22, 0x33, 255]);
        // Big-endian: wire 11 22 33 00; CPIXEL 11 22 33.
        let high_be = PixelFormat {
            big_endian: true,
            ..high
        };
        let fb = decode(&high_be, 1, 1, one_rect(0, 0, 1, 1, &[1, 0x11, 0x22, 0x33])).unwrap();
        assert_eq!(fb.rgba, vec![0x11, 0x22, 0x33, 255]);
    }

    /// When the colour bits fit in both the low and the high three bytes, the
    /// CPIXEL is the first three wire bytes (as TigerVNC's ZRLE codec reads
    /// it): the low bytes for little-endian, the high bytes for big-endian.
    #[test]
    fn zrle_cpixel_fitting_both_ends_uses_first_three_wire_bytes() {
        // 5-bit channels at shifts 19/14/9 occupy bits 9..=23.
        let mid = PixelFormat {
            bits_per_pixel: 32,
            depth: 15,
            big_endian: false,
            true_color: true,
            red_max: 31,
            green_max: 31,
            blue_max: 31,
            red_shift: 19,
            green_shift: 14,
            blue_shift: 9,
        };
        // Pure red at max: word 0x00f8_0000. LE wire 00 00 f8 00 -> CPIXEL 00 00 f8.
        let fb = decode(&mid, 1, 1, one_rect(0, 0, 1, 1, &[1, 0x00, 0x00, 0xf8])).unwrap();
        assert_eq!(fb.rgba, vec![255, 0, 0, 255]);
        // BE wire 00 f8 00 00 -> CPIXEL 00 f8 00.
        let mid_be = PixelFormat {
            big_endian: true,
            ..mid
        };
        let fb = decode(&mid_be, 1, 1, one_rect(0, 0, 1, 1, &[1, 0x00, 0xf8, 0x00])).unwrap();
        assert_eq!(fb.rgba, vec![255, 0, 0, 255]);
    }

    /// A 32 bpp format whose colour bits span all four bytes keeps four-byte
    /// CPIXELs.
    #[test]
    fn zrle_cpixel_full_width_32bpp_is_four_bytes() {
        // Blue at shift 0 and red at shift 24 together need all four bytes.
        let wide = PixelFormat {
            red_shift: 24,
            green_shift: 8,
            blue_shift: 0,
            ..PixelFormat::rgba_32()
        };
        // Word 0x11_00_22_33 (R=0x11, G=0x22, B=0x33): LE wire 33 22 00 11.
        let fb = decode(
            &wide,
            1,
            1,
            one_rect(0, 0, 1, 1, &[1, 0x33, 0x22, 0x00, 0x11]),
        )
        .unwrap();
        assert_eq!(fb.rgba, vec![0x11, 0x22, 0x33, 255]);
    }

    /// At 16 bpp a CPIXEL is the whole two-byte pixel.
    #[test]
    fn zrle_cpixel_16bpp_565() {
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
        // Raw tile: pure green 0x07e0 (LE e0 07), pure blue 0x001f (LE 1f 00).
        let msg = one_rect(0, 0, 2, 1, &[0, 0xe0, 0x07, 0x1f, 0x00]);
        let fb = decode(&pf, 2, 1, msg).unwrap();
        assert_eq!(fb.rgba, rgba(&[G, B]));
    }

    fn expect_malformed(result: crate::Result<Framebuffer>, needle: &str) {
        match result {
            Err(RfbError::Malformed(msg)) => {
                assert!(msg.contains(needle), "{msg:?} should mention {needle:?}")
            }
            other => panic!("expected Malformed({needle:?}), got {other:?}"),
        }
    }

    #[test]
    fn zrle_rejects_unused_subencodings() {
        for sub in [17u8, 127, 129] {
            let msg = one_rect(0, 0, 1, 1, &cat(&[&[sub], &RED]));
            expect_malformed(decode(&PixelFormat::rgba_32(), 1, 1, msg), "subencoding");
        }
    }

    #[test]
    fn zrle_rejects_palette_index_out_of_range() {
        // Packed: 3-entry palette, 2-bit index 3.
        let packed = one_rect(0, 0, 1, 1, &cat(&[&[3], &RED, &GREEN, &BLUE, &[0xc0]]));
        expect_malformed(
            decode(&PixelFormat::rgba_32(), 1, 1, packed),
            "palette index",
        );
        // Palette RLE: 2-entry palette, index 5.
        let rle = one_rect(0, 0, 1, 1, &cat(&[&[130], &RED, &GREEN, &[0x05]]));
        expect_malformed(decode(&PixelFormat::rgba_32(), 1, 1, rle), "palette index");
    }

    #[test]
    fn zrle_rejects_run_longer_than_tile() {
        // A 2x1 tile with a plain-RLE run of 3.
        let plain = one_rect(0, 0, 2, 1, &cat(&[&[128], &RED, &[2]]));
        expect_malformed(decode(&PixelFormat::rgba_32(), 2, 1, plain), "run");
        // An endless chain of 255 continuation bytes is cut off at the tile size.
        let mut endless = cat(&[&[128], &RED]);
        endless.extend(std::iter::repeat_n(255u8, 100));
        let endless = one_rect(0, 0, 2, 1, &endless);
        expect_malformed(decode(&PixelFormat::rgba_32(), 2, 1, endless), "run");
    }

    #[test]
    fn zrle_rejects_data_beyond_the_tiles() {
        // A solid 1x1 tile followed by one stray byte.
        let msg = one_rect(0, 0, 1, 1, &cat(&[&[1], &RED, &[0]]));
        expect_malformed(decode(&PixelFormat::rgba_32(), 1, 1, msg), "beyond");
    }

    #[test]
    fn zrle_truncated_tile_data_is_an_eof_error() {
        // A 2x1 raw tile carries one CPIXEL of the two it needs.
        let msg = one_rect(0, 0, 2, 1, &cat(&[&[0], &RED]));
        match decode(&PixelFormat::rgba_32(), 2, 1, msg) {
            Err(RfbError::Io(e)) => assert_eq!(e.kind(), ErrorKind::UnexpectedEof),
            other => panic!("expected an UnexpectedEof I/O error, got {other:?}"),
        }
    }

    #[test]
    fn zrle_corrupt_zlib_header_is_invalid_data() {
        // 0x78 0x02 fails the zlib FCHECK (0x7802 is not a multiple of 31).
        let mut zlib = wire::stored(true, &cat(&[&[1], &RED]));
        zlib[1] = 0x02;
        let msg = wire::update(&[(0, 0, 1, 1, zlib)]);
        match decode(&PixelFormat::rgba_32(), 1, 1, msg) {
            Err(RfbError::Io(e)) => assert_eq!(e.kind(), ErrorKind::InvalidData),
            other => panic!("expected an InvalidData I/O error, got {other:?}"),
        }
    }

    /// The RFB stream stays in sync after a ZRLE rect: a Raw rect that
    /// follows in the same update decodes from the right offset.
    #[test]
    fn zrle_rect_followed_by_raw_rect() {
        let mut msg = wire::update(&[(0, 0, 1, 1, wire::stored(true, &cat(&[&[1], &GREEN])))]);
        msg[3] = 2; // two rectangles
        msg.extend_from_slice(&1u16.to_be_bytes()); // x
        msg.extend_from_slice(&0u16.to_be_bytes()); // y
        msg.extend_from_slice(&1u16.to_be_bytes()); // w
        msg.extend_from_slice(&1u16.to_be_bytes()); // h
        msg.extend_from_slice(&0i32.to_be_bytes()); // Raw
        msg.extend_from_slice(&[0xff, 0x00, 0x00, 0x00]); // blue (B,G,R,X)
        let mut fb = Framebuffer::new(2, 1);
        let n = FramebufferDecoder::new()
            .read_framebuffer_update(&mut Cursor::new(msg), &PixelFormat::rgba_32(), &mut fb)
            .unwrap();
        assert_eq!(n, 2);
        assert_eq!(fb.rgba, rgba(&[G, B]));
    }
}
