// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **SSIM pipeline's** storage: when the SSIM gate says the screen is a
//! new state, store either a full keyframe or a diff against the last stored
//! keyframe, whichever the rules below pick.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 2: the capture tool"
//! ("a keyframe image when the change is visual, or a diff against the last
//! keyframe when that is smaller", and "a keyframe at least every N minutes
//! of activity so a diff chain never grows without bound").
//!
//! Whether a frame is a new state is decided by perception — SSIM through
//! GuiAssert's `vision-compare`, in `ah_screen_activity::ChangeDetector`. How
//! a new state is *encoded* is not a perceptual question, so it is decided
//! here by exact pixel equality on a grid of [`DEFAULT_BLOCK`]-pixel blocks:
//! a diff carries exactly the blocks whose pixels differ from the keyframe,
//! packed into one PNG atlas, and applying it to the keyframe reproduces the
//! frame bit for bit (tested below). Diffs are always against the last
//! **keyframe**, never chained, so reading any state needs one keyframe and
//! at most one diff.

use std::io::Cursor;

use serde::{Deserialize, Serialize};

/// Block edge in pixels for diffs: small enough that a changed line of text
/// costs a few blocks, large enough that the block index stays tiny.
pub const DEFAULT_BLOCK: u32 = 32;

/// Columns of the diff atlas (blocks per atlas row).
const ATLAS_COLUMNS: usize = 32;

const DIFF_MAGIC: &[u8; 4] = b"AHSD";
const DIFF_VERSION: u8 = 1;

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

/// An 8-bit RGBA image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    /// Row-major, 4 bytes per pixel.
    pub pixels: Vec<u8>,
}

impl RgbaFrame {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    fn offset(&self, x: u32, y: u32) -> usize {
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
}

/// The blocks (`[column, row]`, row-major order) whose pixels differ between
/// `reference` and `frame`.
pub fn changed_blocks(
    reference: &RgbaFrame,
    frame: &RgbaFrame,
    block: u32,
) -> Result<Vec<[u32; 2]>, FrameError> {
    if (reference.width, reference.height) != (frame.width, frame.height) {
        return Err(FrameError::SizeMismatch(
            reference.width,
            reference.height,
            frame.width,
            frame.height,
        ));
    }
    let cols = frame.width.div_ceil(block);
    let rows = frame.height.div_ceil(block);
    let mut changed = Vec::new();
    for by in 0..rows {
        for bx in 0..cols {
            let x0 = bx * block;
            let x1 = (x0 + block).min(frame.width);
            let differs = (by * block..((by + 1) * block).min(frame.height)).any(|y| {
                let (a, b) = (reference.offset(x0, y), reference.offset(x1, y));
                reference.pixels[a..b] != frame.pixels[a..b]
            });
            if differs {
                changed.push([bx, by]);
            }
        }
    }
    Ok(changed)
}

#[derive(Debug, Serialize, Deserialize)]
struct DiffHeader {
    width: u32,
    height: u32,
    block: u32,
    columns: u32,
    blocks: Vec<[u32; 2]>,
}

/// Encode the `blocks` of `frame` as a diff: magic, version, a JSON header
/// (frame size, block size, block list) and one PNG atlas of the blocks.
pub fn encode_diff(
    frame: &RgbaFrame,
    blocks: &[[u32; 2]],
    block: u32,
) -> Result<Vec<u8>, FrameError> {
    let columns = blocks.len().clamp(1, ATLAS_COLUMNS);
    let rows = blocks.len().div_ceil(columns).max(1);
    let mut atlas = RgbaFrame::new(columns as u32 * block, rows as u32 * block);
    for (i, [bx, by]) in blocks.iter().enumerate() {
        let (ax, ay) = ((i % columns) as u32 * block, (i / columns) as u32 * block);
        copy_block(frame, bx * block, by * block, &mut atlas, ax, ay, block);
    }
    let header = serde_json::to_vec(&DiffHeader {
        width: frame.width,
        height: frame.height,
        block,
        columns: columns as u32,
        blocks: blocks.to_vec(),
    })
    .map_err(|e| FrameError::MalformedDiff(e.to_string()))?;
    let mut out = Vec::with_capacity(16 + header.len());
    out.extend_from_slice(DIFF_MAGIC);
    out.push(DIFF_VERSION);
    out.extend_from_slice(&(header.len() as u32).to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&atlas.encode_png()?);
    Ok(out)
}

/// Apply a diff to its keyframe, returning the frame it encodes.
pub fn apply_diff(keyframe: &RgbaFrame, diff: &[u8]) -> Result<RgbaFrame, FrameError> {
    let bad = |m: &str| FrameError::MalformedDiff(m.to_string());
    if diff.len() < 9 || &diff[..4] != DIFF_MAGIC || diff[4] != DIFF_VERSION {
        return Err(bad("bad magic or version"));
    }
    let len = u32::from_le_bytes([diff[5], diff[6], diff[7], diff[8]]) as usize;
    let header_end = 9usize
        .checked_add(len)
        .filter(|e| *e <= diff.len())
        .ok_or_else(|| bad("header length"))?;
    let header: DiffHeader = serde_json::from_slice(&diff[9..header_end])
        .map_err(|e| FrameError::MalformedDiff(e.to_string()))?;
    if (header.width, header.height) != (keyframe.width, keyframe.height) {
        return Err(FrameError::SizeMismatch(
            keyframe.width,
            keyframe.height,
            header.width,
            header.height,
        ));
    }
    if header.block == 0 || header.columns == 0 {
        return Err(bad("zero block or columns"));
    }
    let atlas = RgbaFrame::decode_png(&diff[header_end..])?;
    let mut out = keyframe.clone();
    let columns = header.columns as usize;
    for (i, [bx, by]) in header.blocks.iter().enumerate() {
        let (ax, ay) = (
            (i % columns) as u32 * header.block,
            (i / columns) as u32 * header.block,
        );
        if ax + header.block > atlas.width || ay + header.block > atlas.height {
            return Err(bad("atlas too small for its block list"));
        }
        if bx * header.block >= out.width || by * header.block >= out.height {
            return Err(bad("block outside the frame"));
        }
        copy_block(
            &atlas,
            ax,
            ay,
            &mut out,
            bx * header.block,
            by * header.block,
            header.block,
        );
    }
    Ok(out)
}

/// Copy a `block`-sized square from `src` at (sx, sy) to `dst` at (dx, dy),
/// clipped to both images.
fn copy_block(
    src: &RgbaFrame,
    sx: u32,
    sy: u32,
    dst: &mut RgbaFrame,
    dx: u32,
    dy: u32,
    block: u32,
) {
    let w = block.min(src.width.saturating_sub(sx)).min(dst.width.saturating_sub(dx));
    let h = block.min(src.height.saturating_sub(sy)).min(dst.height.saturating_sub(dy));
    for row in 0..h {
        let s = src.offset(sx, sy + row);
        let d = dst.offset(dx, dy + row);
        let n = w as usize * 4;
        dst.pixels[d..d + n].copy_from_slice(&src.pixels[s..s + n]);
    }
}

/// How a new state is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StoreKind {
    Keyframe,
    Diff,
}

/// Whether a new state *may* be a diff: there is a keyframe of the same size,
/// stored less than `keyframe_interval_ms` ago. When this says `Diff`, the
/// caller still stores a keyframe if the diff is not smaller
/// ([`final_kind`]).
pub fn candidate_kind(
    keyframe: Option<(u64, (u32, u32))>,
    t_ms: u64,
    size: (u32, u32),
    keyframe_interval_ms: u64,
) -> StoreKind {
    match keyframe {
        Some((at, key_size))
            if key_size == size && t_ms.saturating_sub(at) < keyframe_interval_ms =>
        {
            StoreKind::Diff
        }
        _ => StoreKind::Keyframe,
    }
}

/// A diff is stored only when it is smaller than the full frame.
pub fn final_kind(diff_len: usize, keyframe_len: usize) -> StoreKind {
    if diff_len < keyframe_len {
        StoreKind::Diff
    } else {
        StoreKind::Keyframe
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(w: u32, h: u32, seed: u8) -> RgbaFrame {
        let mut f = RgbaFrame::new(w, h);
        for (i, p) in f.pixels.chunks_exact_mut(4).enumerate() {
            let v = (i as u32 / 7) as u8 ^ seed;
            p.copy_from_slice(&[v, v.wrapping_mul(3), 200, 255]);
        }
        f
    }

    fn paint(f: &mut RgbaFrame, x: u32, y: u32, w: u32, h: u32) {
        for yy in y..y + h {
            for xx in x..x + w {
                let o = f.offset(xx, yy);
                f.pixels[o..o + 4].copy_from_slice(&[1, 2, 3, 255]);
            }
        }
    }

    #[test]
    fn identical_frames_have_no_changed_blocks() {
        let a = frame(100, 70, 1);
        assert!(changed_blocks(&a, &a.clone(), 32).unwrap().is_empty());
    }

    #[test]
    fn changed_blocks_are_exactly_the_touched_ones_including_edges() {
        let a = frame(100, 70, 1);
        let mut b = a.clone();
        paint(&mut b, 33, 0, 2, 2); // block [1,0]
        paint(&mut b, 99, 69, 1, 1); // the partial bottom-right block [3,2]
        assert_eq!(changed_blocks(&a, &b, 32).unwrap(), vec![[1, 0], [3, 2]]);
    }

    #[test]
    fn a_diff_applied_to_its_keyframe_reproduces_the_frame() {
        let key = frame(130, 90, 1);
        let mut next = key.clone();
        paint(&mut next, 0, 0, 40, 5);
        paint(&mut next, 120, 80, 10, 10);
        let blocks = changed_blocks(&key, &next, 32).unwrap();
        let diff = encode_diff(&next, &blocks, 32).unwrap();
        assert_eq!(apply_diff(&key, &diff).unwrap(), next);
    }

    #[test]
    fn png_round_trip_is_lossless() {
        let f = frame(37, 23, 9);
        assert_eq!(RgbaFrame::decode_png(&f.encode_png().unwrap()).unwrap(), f);
    }

    #[test]
    fn a_small_change_makes_a_much_smaller_diff_than_a_keyframe() {
        let key = frame(640, 400, 3);
        let mut next = key.clone();
        paint(&mut next, 100, 100, 60, 12);
        let blocks = changed_blocks(&key, &next, DEFAULT_BLOCK).unwrap();
        let diff = encode_diff(&next, &blocks, DEFAULT_BLOCK).unwrap();
        let full = next.encode_png().unwrap();
        assert!(
            diff.len() * 4 < full.len(),
            "diff {} vs full {}",
            diff.len(),
            full.len()
        );
        assert_eq!(final_kind(diff.len(), full.len()), StoreKind::Diff);
    }

    #[test]
    fn keyframe_rules() {
        let size = (1280, 800);
        // No keyframe yet, a resize, or an old keyframe: a keyframe.
        assert_eq!(candidate_kind(None, 0, size, 300_000), StoreKind::Keyframe);
        assert_eq!(
            candidate_kind(Some((0, (640, 400))), 1, size, 300_000),
            StoreKind::Keyframe
        );
        assert_eq!(
            candidate_kind(Some((0, size)), 300_000, size, 300_000),
            StoreKind::Keyframe
        );
        // A recent keyframe of the same size: a diff, if smaller.
        assert_eq!(
            candidate_kind(Some((0, size)), 299_999, size, 300_000),
            StoreKind::Diff
        );
        assert_eq!(final_kind(10, 11), StoreKind::Diff);
        assert_eq!(final_kind(11, 11), StoreKind::Keyframe);
    }

    #[test]
    fn malformed_diffs_are_refused() {
        let key = frame(64, 64, 0);
        let good = encode_diff(&key, &[[0, 0]], 32).unwrap();
        assert!(apply_diff(&key, b"nope").is_err());
        let mut bad_len = good.clone();
        bad_len[5..9].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(apply_diff(&key, &bad_len).is_err());
        assert!(
            apply_diff(&frame(32, 32, 0), &good).is_err(),
            "size mismatch"
        );
    }
}
