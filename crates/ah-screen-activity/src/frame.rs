// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Frames in memory: 8-bit RGBA images decoded from the PNGs GuiAssert
//! captures, and the blanking that removes excluded content from them.
//!
//! A captured frame is decoded here and redacted **in memory**, before it is
//! compared (SSIM), encoded for storage or read by OCR (SAA-AREQ5; spec §
//! "Capture building blocks as implemented (SDS15)"). Blanking paints opaque
//! black: a blanked area carries no pixel of what was there, and a constant
//! colour compresses to almost nothing.

use std::io::Cursor;

/// What can go wrong with a frame.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("PNG decode: {0}")]
    Decode(#[from] png::DecodingError),
    #[error("PNG encode: {0}")]
    Encode(#[from] png::EncodingError),
    #[error("unsupported PNG layout: {0}")]
    Unsupported(String),
    #[error("frames differ in size: {0}x{1} vs {2}x{3}")]
    SizeMismatch(u32, u32, u32, u32),
    #[error("malformed diff: {0}")]
    MalformedDiff(String),
}

/// The colour a blanked area is painted (opaque black).
pub const BLANK: [u8; 4] = [0, 0, 0, 255];

/// An 8-bit RGBA image.
#[derive(Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    /// Row-major, 4 bytes per pixel.
    pub pixels: Vec<u8>,
}

/// Never print pixels: a frame's `Debug` names its size only, so a frame of
/// captured content cannot reach a log through a `{:?}`.
impl std::fmt::Debug for RgbaFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RgbaFrame({}x{})", self.width, self.height)
    }
}

impl RgbaFrame {
    /// A transparent-black frame of `width` x `height`.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    /// The byte offset of pixel `(x, y)`.
    pub fn offset(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }

    /// Decode a PNG (8-bit gray, RGB or RGBA, any palette) into RGBA.
    pub fn decode_png(bytes: &[u8]) -> Result<Self, FrameError> {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| FrameError::Unsupported("image too large".into()))?;
        let mut buf = vec![0; size];
        let info = reader.next_frame(&mut buf)?;
        buf.truncate(info.buffer_size());
        let (w, h) = (info.width, info.height);
        let pixels = match info.color_type {
            png::ColorType::Rgba => buf,
            png::ColorType::Rgb => {
                buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect()
            }
            png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::GrayscaleAlpha => {
                buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect()
            }
            other => return Err(FrameError::Unsupported(format!("{other:?}"))),
        };
        if pixels.len() != w as usize * h as usize * 4 {
            return Err(FrameError::Unsupported("unexpected row layout".into()));
        }
        Ok(Self {
            width: w,
            height: h,
            pixels,
        })
    }

    /// Encode as RGBA PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>, FrameError> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Balanced);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&self.pixels)?;
        }
        Ok(out)
    }

    /// Paint the image-pixel rectangle `[x, y, w, h]` (clipped to the frame;
    /// negative origins allowed) with [`BLANK`]. Returns how many pixels were
    /// painted.
    pub fn blank_image_rect(&mut self, rect: [i64; 4]) -> u64 {
        let [x, y, w, h] = rect;
        let x0 = x.clamp(0, i64::from(self.width));
        let y0 = y.clamp(0, i64::from(self.height));
        let x1 = x.saturating_add(w.max(0)).clamp(0, i64::from(self.width));
        let y1 = y.saturating_add(h.max(0)).clamp(0, i64::from(self.height));
        if x1 <= x0 || y1 <= y0 {
            return 0;
        }
        for row in y0..y1 {
            let start = self.offset(x0 as u32, row as u32);
            let end = self.offset(x1 as u32, row as u32);
            for px in self.pixels[start..end].chunks_exact_mut(4) {
                px.copy_from_slice(&BLANK);
            }
        }
        ((x1 - x0) * (y1 - y0)) as u64
    }

    /// Paint everything.
    pub fn blank_all(&mut self) {
        for px in self.pixels.chunks_exact_mut(4) {
            px.copy_from_slice(&BLANK);
        }
    }

    /// How many pixels are exactly `rgb` (alpha ignored): the tests' search
    /// for a fixture's flat colour.
    pub fn count_colour(&self, rgb: [u8; 3]) -> usize {
        self.pixels.chunks_exact(4).filter(|p| p[..3] == rgb).count()
    }
}

/// Where a frame sits on the desktop: `desktop = origin + image / scale`
/// (GuiAssert's rule, `ImageRef::desktop_point`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Desktop coordinates of the frame's top-left pixel.
    pub origin: [i64; 2],
    /// Image pixels per desktop unit.
    pub scale: f64,
}

impl Placement {
    /// Whether the scale is a positive finite number. A frame without one
    /// cannot be redacted: [`Placement::image_rect`] falls back to 1, which
    /// would blank a quarter of a field in a 2x frame.
    pub fn has_valid_scale(&self) -> bool {
        self.scale.is_finite() && self.scale > 0.0
    }

    /// The image-pixel rectangle covering the desktop rectangle `rect`,
    /// rounded **outward** and grown by `margin` image pixels on every side,
    /// so antialiased edges and focus rings are covered too.
    pub fn image_rect(&self, rect: [i64; 4], margin: i64) -> [i64; 4] {
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        let x0 = ((rect[0] - self.origin[0]) as f64 * scale).floor() as i64 - margin;
        let y0 = ((rect[1] - self.origin[1]) as f64 * scale).floor() as i64 - margin;
        let x1 = ((rect[0] + rect[2] - self.origin[0]) as f64 * scale).ceil() as i64 + margin;
        let y1 = ((rect[1] + rect[3] - self.origin[1]) as f64 * scale).ceil() as i64 + margin;
        [x0, y0, x1 - x0, y1 - y0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, rgb: [u8; 3]) -> RgbaFrame {
        let mut f = RgbaFrame::new(w, h);
        for p in f.pixels.chunks_exact_mut(4) {
            p.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        f
    }

    #[test]
    fn blanking_is_clipped_and_counted() {
        let mut f = solid(10, 10, [9, 9, 9]);
        assert_eq!(f.blank_image_rect([-5, -5, 7, 7]), 4);
        assert_eq!(f.blank_image_rect([8, 8, 100, 100]), 4);
        assert_eq!(f.blank_image_rect([20, 20, 5, 5]), 0);
        assert_eq!(f.blank_image_rect([1, 1, -3, 4]), 0);
        assert_eq!(f.count_colour([9, 9, 9]), 100 - 8);
        f.blank_all();
        assert_eq!(f.count_colour([0, 0, 0]), 100);
    }

    #[test]
    fn png_round_trip_keeps_pixels() {
        let mut f = solid(7, 3, [200, 10, 30]);
        f.blank_image_rect([2, 1, 2, 1]);
        let back = RgbaFrame::decode_png(&f.encode_png().unwrap()).unwrap();
        assert_eq!(back, f);
    }

    #[test]
    fn placement_rounds_outward_with_margin() {
        let p = Placement {
            origin: [100, 50],
            scale: 2.0,
        };
        assert_eq!(p.image_rect([110, 60, 5, 5], 0), [20, 20, 10, 10]);
        assert_eq!(p.image_rect([110, 60, 5, 5], 2), [18, 18, 14, 14]);
        let odd = Placement {
            origin: [0, 0],
            scale: 1.5,
        };
        // 1.5 → floor 1, 4.5 → ceil 5.
        assert_eq!(odd.image_rect([1, 1, 2, 2], 0), [1, 1, 4, 4]);
        let broken = Placement {
            origin: [0, 0],
            scale: f64::NAN,
        };
        assert_eq!(broken.image_rect([1, 1, 2, 2], 0), [1, 1, 2, 2]);
    }

    #[test]
    fn debug_never_prints_pixels() {
        let f = solid(2, 2, [1, 2, 3]);
        assert_eq!(format!("{f:?}"), "RgbaFrame(2x2)");
    }
}
