// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(unsafe_code)] // This module is the Vision FFI boundary; the rest of the crate forbids unsafe.

//! macOS Apple **Vision** OCR backend (VM3).
//!
//! [`VisionOcr`] wraps the Objective-C shim (`csrc/ocr_shim.m`, built + linked
//! against Vision/CoreGraphics/CoreText/Foundation by `build.rs`). The shim runs
//! `VNRecognizeTextRequest` (accurate level) and reports each observation in
//! Vision's native **normalized, bottom-left-origin** coordinates via a callback;
//! this module converts those to **top-left pixel** boxes with the pure,
//! separately-unit-tested [`vision_norm_to_pixel`](super::vision_norm_to_pixel).

use super::{Ocr, TextObservation, vision_norm_to_pixel};
use crate::error::{Result, RfbError};
use crate::rfb::Framebuffer;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};

/// Callback the shim invokes once per recognized text run, in Vision's native
/// space (normalized `[0,1]`, bottom-left origin).
type OcrObservationCb = extern "C" fn(*mut c_void, *const c_char, f64, f64, f64, f64, f64);

unsafe extern "C" {
    /// Defined in `csrc/ocr_shim.m`. Runs Vision over the RGBA image and calls
    /// `cb(ctx, ...)` per observation. 0 = success; negative = shim error.
    fn ah_ocr_recognize(
        rgba: *const u8,
        width: usize,
        height: usize,
        cb: OcrObservationCb,
        ctx: *mut c_void,
    ) -> c_int;
}

/// One observation as the shim reported it, before the coordinate transform.
struct RawObs {
    text: String,
    confidence: f32,
    nx: f64,
    ny: f64,
    nw: f64,
    nh: f64,
}

/// The FFI sink: `ctx` is a `&mut Vec<RawObs>` owned by [`VisionOcr::recognize`].
extern "C" fn collect_cb(
    ctx: *mut c_void,
    text: *const c_char,
    confidence: f64,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) {
    // SAFETY: `ctx` is the `&mut Vec<RawObs>` recognize() passed in, live for the
    // duration of the `ah_ocr_recognize` call; `text` is a NUL-terminated UTF-8
    // string valid for this call (guaranteed by the shim).
    let out = unsafe { &mut *(ctx as *mut Vec<RawObs>) };
    let text = if text.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned()
    };
    out.push(RawObs {
        text,
        confidence: confidence as f32,
        nx: x,
        ny: y,
        nw: w,
        nh: h,
    });
}

/// Apple Vision OCR backend. Cheap to construct; holds no state.
#[derive(Debug, Default, Clone, Copy)]
pub struct VisionOcr;

impl VisionOcr {
    /// Construct the backend.
    #[must_use]
    pub fn new() -> Self {
        VisionOcr
    }
}

impl Ocr for VisionOcr {
    fn recognize(&self, image: &Framebuffer) -> Result<Vec<TextObservation>> {
        if image.width == 0 || image.height == 0 {
            return Ok(Vec::new());
        }
        let expected = image.width as usize * image.height as usize * 4;
        if image.rgba.len() != expected {
            return Err(RfbError::Ocr(format!(
                "framebuffer rgba length {} != width*height*4 ({})",
                image.rgba.len(),
                expected
            )));
        }

        let mut raw: Vec<RawObs> = Vec::new();
        // SAFETY: `rgba` points to `expected` valid bytes; `collect_cb` only reads
        // `ctx` as the `&mut Vec<RawObs>` we pass here; the shim does not retain
        // any pointer past the call.
        let rc = unsafe {
            ah_ocr_recognize(
                image.rgba.as_ptr(),
                image.width as usize,
                image.height as usize,
                collect_cb,
                std::ptr::from_mut(&mut raw) as *mut c_void,
            )
        };
        if rc != 0 {
            return Err(RfbError::Ocr(format!(
                "Apple Vision recognition failed (shim code {rc})"
            )));
        }

        Ok(raw
            .into_iter()
            .map(|o| TextObservation {
                bbox_px: vision_norm_to_pixel(
                    o.nx,
                    o.ny,
                    o.nw,
                    o.nh,
                    u32::from(image.width),
                    u32::from(image.height),
                ),
                text: o.text,
                confidence: o.confidence,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::BoundingBox;

    unsafe extern "C" {
        /// Test fixture renderer from the shim: draw `text` at a top-left pixel
        /// origin and report the actual drawn pixel rect. See `csrc/ocr_shim.m`.
        fn ah_ocr_render_text(
            rgba: *mut u8,
            width: usize,
            height: usize,
            text: *const c_char,
            origin_x: f64,
            origin_y: f64,
            font_size: f64,
            out_x: *mut f64,
            out_y: *mut f64,
            out_w: *mut f64,
            out_h: *mut f64,
        ) -> c_int;
    }

    /// Render one word onto `fb` at a top-left pixel origin; return the ground
    /// truth pixel rect the shim actually drew into.
    fn render_word(
        fb: &mut Framebuffer,
        text: &str,
        origin_x: f64,
        origin_y: f64,
        font: f64,
    ) -> BoundingBox {
        let c = std::ffi::CString::new(text).unwrap();
        let (mut x, mut y, mut w, mut h) = (0f64, 0f64, 0f64, 0f64);
        let rc = unsafe {
            ah_ocr_render_text(
                fb.rgba.as_mut_ptr(),
                fb.width as usize,
                fb.height as usize,
                c.as_ptr(),
                origin_x,
                origin_y,
                font,
                &mut x,
                &mut y,
                &mut w,
                &mut h,
            )
        };
        assert_eq!(rc, 0, "shim render_text failed (code {rc})");
        BoundingBox {
            x: x.round() as u32,
            y: y.round() as u32,
            width: w.round() as u32,
            height: h.round() as u32,
        }
    }

    /// A white RGBA canvas to draw known text onto.
    fn white_canvas(width: u16, height: u16) -> Framebuffer {
        Framebuffer {
            width,
            height,
            rgba: vec![255u8; width as usize * height as usize * 4],
        }
    }

    /// Does `probe`'s center fall inside `region` inflated by `pad` px?
    fn center_within(probe: &BoundingBox, region: &BoundingBox, pad: u32) -> bool {
        let (cx, cy) = probe.center();
        let x0 = region.x.saturating_sub(pad);
        let y0 = region.y.saturating_sub(pad);
        let x1 = region.x + region.width + pad;
        let y1 = region.y + region.height + pad;
        cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1
    }

    /// Real OCR over a Core-Graphics-rendered fixture with KNOWN words at KNOWN
    /// pixel rects. Renders "HELLO" in the top-left quadrant and "WORLD" in the
    /// bottom-right quadrant, then asserts Vision recognizes both AND that each
    /// returned pixel box lands in the region it was drawn — a real position
    /// check (a Y-flip bug would put the box in the wrong quadrant and fail).
    ///
    /// This MUST run (Vision is available on this macOS host); it never skips.
    #[test]
    fn vision_recognizes_rendered_words_at_expected_positions() {
        let mut fb = white_canvas(600, 400);
        // Ground-truth rects (top-left pixel origin) reported by the renderer.
        let hello_region = render_word(&mut fb, "HELLO", 40.0, 40.0, 80.0);
        let world_region = render_word(&mut fb, "WORLD", 300.0, 280.0, 80.0);

        // Sanity: the two words really are in opposite quadrants.
        assert!(
            hello_region.x < 300 && hello_region.y < 200,
            "HELLO top-left: {hello_region:?}"
        );
        assert!(
            world_region.x >= 200 && world_region.y >= 200,
            "WORLD bottom-right: {world_region:?}"
        );

        let ocr = VisionOcr::new();
        let observations = ocr.recognize(&fb).unwrap();
        assert!(
            !observations.is_empty(),
            "Vision returned no text for the rendered fixture (Vision should be available on this host)"
        );

        // Find each known word (case/whitespace-normalized) and check its box.
        let find = |want: &str| -> &TextObservation {
            observations
                .iter()
                .find(|o| super::super::text_matches(&o.text, want))
                .unwrap_or_else(|| {
                    let all: Vec<_> = observations.iter().map(|o| o.text.as_str()).collect();
                    panic!("expected to recognize {want:?}; got {all:?}")
                })
        };

        let hello = find("hello");
        let world = find("world");

        // Real position assertions: each box's center sits within the region we
        // drew the word into (with a tolerance for glyph metrics vs recognizer
        // padding), NOT just somewhere on the 600x400 canvas.
        assert!(
            center_within(&hello.bbox_px, &hello_region, 40),
            "HELLO box {:?} not within drawn region {hello_region:?}",
            hello.bbox_px
        );
        assert!(
            center_within(&world.bbox_px, &world_region, 40),
            "WORLD box {:?} not within drawn region {world_region:?}",
            world.bbox_px
        );
        // And crucially they are NOT swapped (proves the Y-flip is right).
        assert!(!center_within(&hello.bbox_px, &world_region, 40));
        assert!(!center_within(&world.bbox_px, &hello_region, 40));

        // locate() returns the right box for a present query and empty for absent.
        let hits = ocr.locate(&fb, "world").unwrap();
        assert_eq!(hits.len(), 1, "locate(world) hits: {hits:?}");
        assert!(center_within(&hits[0], &world_region, 40));
        assert!(
            ocr.locate(&fb, "notpresentanywhere").unwrap().is_empty(),
            "locate of an absent query must be empty"
        );
    }
}
