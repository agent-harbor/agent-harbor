// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-side **OCR** (VM3): turn a captured guest framebuffer into recognized
//! text with **pixel** bounding boxes, behind a pluggable [`Ocr`] backend.
//!
//! # Coordinate model
//!
//! Every box this module returns is a [`BoundingBox`] in **framebuffer / image
//! pixels** with a **top-left origin** — the exact space VM1's
//! [`Framebuffer`](crate::rfb::Framebuffer) and VM2's
//! [`click`](crate::VncClient::click) already use, so an OCR box center feeds a
//! `PointerEvent` with no further conversion (that is what VM4's `click-text`
//! will do).
//!
//! # Backends
//!
//! The [`Ocr`] trait is the seam. The default (and, today, only) backend is
//! **Apple Vision** (`VNRecognizeTextRequest`, accurate level) — see
//! [`vision::VisionOcr`], compiled from an Objective-C shim on macOS only. A
//! non-Apple backend (e.g. Tesseract) can be added later behind the same trait
//! without touching callers. Backend selection is explicit and documented via
//! [`default_backend`].
//!
//! # What stays cross-platform
//!
//! The trait, the pixel [`BoundingBox`]/[`TextObservation`] types, the
//! [`locate`](Ocr::locate) matcher, and the Vision **coordinate transform**
//! ([`vision_norm_to_pixel`]) are pure Rust and build + unit-test on every host.
//! Only the Vision FFI is `cfg(target_os = "macos")`.

use crate::error::Result;
use crate::rfb::Framebuffer;

#[cfg(target_os = "macos")]
pub mod vision;

#[cfg(target_os = "macos")]
pub use vision::VisionOcr;

/// A bounding box in **framebuffer/image pixels**, **top-left origin**.
///
/// `(x, y)` is the top-left corner; `width`/`height` extend right/down. This is
/// the same pixel space as [`Framebuffer`] and VM2 pointer events, so
/// [`BoundingBox::center`] is directly clickable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundingBox {
    /// Left edge, pixels from the image's left.
    pub x: u32,
    /// Top edge, pixels from the image's top.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl BoundingBox {
    /// The box center in pixels (rounding toward the top-left on a tie), ready to
    /// hand to [`VncClient::click`](crate::VncClient::click).
    #[must_use]
    pub fn center(&self) -> (u32, u32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }
}

/// One recognized text run with its pixel box and the backend's confidence.
#[derive(Debug, Clone, PartialEq)]
pub struct TextObservation {
    /// The recognized text (as the backend returned it — not case-folded).
    pub text: String,
    /// The text's bounding box in image pixels, top-left origin.
    pub bbox_px: BoundingBox,
    /// Backend confidence in `[0.0, 1.0]` (Vision's `VNConfidence`).
    pub confidence: f32,
}

/// A pluggable OCR backend over VM1 RGBA framebuffers.
///
/// Input is VM1's [`Framebuffer`] (the `capture_framebuffer()` output) so a
/// screenshot flows straight into OCR (VM4 wires screenshot → OCR → click).
pub trait Ocr {
    /// Recognize all text in `image`, returning one [`TextObservation`] per text
    /// run the backend reports (Vision groups text into line/word-level
    /// observations; well-separated words come back as separate runs).
    fn recognize(&self, image: &Framebuffer) -> Result<Vec<TextObservation>>;

    /// Return the pixel box(es) of every observation whose text **matches**
    /// `query`.
    ///
    /// # Matching rule (case-insensitive, whitespace-normalized substring)
    ///
    /// Both the observation text and `query` are ASCII-case-folded and have
    /// their runs of ASCII whitespace collapsed to a single space (and trimmed);
    /// an observation matches when the normalized `query` occurs as a
    /// **substring** of the normalized observation text. So `"log in"` matches an
    /// observation reading `"Log  In"`, and `"world"` matches `"WORLD"`. An empty
    /// or whitespace-only `query` matches nothing. See [`text_matches`].
    fn locate(&self, image: &Framebuffer, query: &str) -> Result<Vec<BoundingBox>> {
        Ok(self
            .recognize(image)?
            .into_iter()
            .filter(|obs| text_matches(&obs.text, query))
            .map(|obs| obs.bbox_px)
            .collect())
    }
}

/// The [`Ocr::locate`] matching predicate, as a pure function (documented there).
///
/// Case-insensitive (ASCII), whitespace-normalized **substring** containment.
/// An empty/whitespace-only `query` never matches.
#[must_use]
pub fn text_matches(text: &str, query: &str) -> bool {
    let q = normalize(query);
    if q.is_empty() {
        return false;
    }
    normalize(text).contains(&q)
}

/// ASCII-lowercase and collapse/trim ASCII whitespace runs to single spaces.
fn normalize(s: &str) -> String {
    s.split_whitespace().map(str::to_ascii_lowercase).collect::<Vec<_>>().join(" ")
}

/// Convert one Vision rectangle — **normalized `[0,1]`, bottom-left origin** — to
/// a **top-left-origin pixel** [`BoundingBox`] for an `img_w` × `img_h` image.
///
/// Vision's `boundingBox` is normalized to the image and uses Core Graphics'
/// bottom-left origin, so the Y axis is flipped relative to our top-left pixel
/// space. The normalized box's **top edge** is `ny + nh`; its top-left-origin
/// pixel top is therefore `(1 - (ny + nh)) * img_h`. X scales directly.
///
/// This is the one easy-to-get-wrong step in the Vision path, kept pure and
/// independent of the FFI so it is unit-tested against hand-computed values.
#[must_use]
pub fn vision_norm_to_pixel(
    nx: f64,
    ny: f64,
    nw: f64,
    nh: f64,
    img_w: u32,
    img_h: u32,
) -> BoundingBox {
    let w = f64::from(img_w);
    let h = f64::from(img_h);
    let px = (nx * w).round().clamp(0.0, w);
    let pw = (nw * w).round().clamp(0.0, w);
    // Flip Y: normalized top edge (ny + nh) maps to the pixel top.
    let py = ((1.0 - (ny + nh)) * h).round().clamp(0.0, h);
    let ph = (nh * h).round().clamp(0.0, h);
    BoundingBox {
        x: px as u32,
        y: py as u32,
        width: pw as u32,
        height: ph as u32,
    }
}

/// The default OCR backend for this host.
///
/// - **macOS:** [`vision::VisionOcr`] (Apple Vision, `VNRecognizeTextRequest`).
/// - **other:** no backend is bundled yet — returns [`RfbError::Ocr`] naming the
///   situation, so a caller fails loudly instead of silently degrading.
pub fn default_backend() -> Result<Box<dyn Ocr>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(vision::VisionOcr::new()))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(crate::error::RfbError::Ocr(
            "no OCR backend is bundled for this platform; Apple Vision is macOS-only and no \
             non-Apple backend is compiled in yet"
                .to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- coordinate transform: hand-computed corners + a midpoint ----

    #[test]
    fn transform_full_image_covers_everything() {
        // Whole normalized square → whole image.
        let b = vision_norm_to_pixel(0.0, 0.0, 1.0, 1.0, 100, 50);
        assert_eq!(
            b,
            BoundingBox {
                x: 0,
                y: 0,
                width: 100,
                height: 50
            }
        );
    }

    #[test]
    fn transform_bottom_left_quadrant_maps_to_top_left_pixel_bottom() {
        // Normalized bottom-left quarter (origin 0,0) is at the image's BOTTOM in
        // top-left pixel space → y starts at half the height.
        let b = vision_norm_to_pixel(0.0, 0.0, 0.5, 0.5, 100, 100);
        assert_eq!(
            b,
            BoundingBox {
                x: 0,
                y: 50,
                width: 50,
                height: 50
            }
        );
    }

    #[test]
    fn transform_top_right_quadrant() {
        // Normalized top-right quarter (origin 0.5,0.5) → top-right in pixels.
        let b = vision_norm_to_pixel(0.5, 0.5, 0.5, 0.5, 100, 100);
        assert_eq!(
            b,
            BoundingBox {
                x: 50,
                y: 0,
                width: 50,
                height: 50
            }
        );
    }

    #[test]
    fn transform_centered_box_stays_centered() {
        // A centered normalized box on a non-square image; the pixel center must
        // be the image center (100, 50) for a 200x100 image.
        let b = vision_norm_to_pixel(0.25, 0.25, 0.5, 0.5, 200, 100);
        assert_eq!(
            b,
            BoundingBox {
                x: 50,
                y: 25,
                width: 100,
                height: 50
            }
        );
        assert_eq!(b.center(), (100, 50));
    }

    // ---- locate matching rule ----

    #[test]
    fn text_matches_is_case_and_whitespace_insensitive_substring() {
        assert!(text_matches("WORLD", "world"));
        assert!(text_matches("Log  In", "log in"));
        assert!(text_matches("Continue", "tin")); // substring
        assert!(!text_matches("Continue", "world"));
        assert!(!text_matches("anything", "   ")); // whitespace-only query
        assert!(!text_matches("anything", "")); // empty query
    }

    // ---- locate over a mock backend (cross-platform) ----

    struct MockOcr(Vec<TextObservation>);
    impl Ocr for MockOcr {
        fn recognize(&self, _image: &Framebuffer) -> Result<Vec<TextObservation>> {
            Ok(self.0.clone())
        }
    }

    fn obs(text: &str, x: u32, y: u32) -> TextObservation {
        TextObservation {
            text: text.to_string(),
            bbox_px: BoundingBox {
                x,
                y,
                width: 10,
                height: 4,
            },
            confidence: 1.0,
        }
    }

    #[test]
    fn locate_returns_matching_box_and_empty_for_absent() {
        let ocr = MockOcr(vec![obs("Hello", 5, 6), obs("World", 40, 80)]);
        let img = Framebuffer::new(1, 1);

        let hit = ocr.locate(&img, "world").unwrap();
        assert_eq!(
            hit,
            vec![BoundingBox {
                x: 40,
                y: 80,
                width: 10,
                height: 4
            }]
        );

        assert!(ocr.locate(&img, "absent").unwrap().is_empty());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn default_backend_errors_off_macos() {
        assert!(default_backend().is_err());
    }
}
