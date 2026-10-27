// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 1 of the **Screen Activity Archive**: deciding when a screen has
//! changed enough to record a new state, and finding windows in a frame from
//! its pixels alone.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 1: capture building
//! blocks" ("Change detection", "Vision fallback"), and
//! `specs/Computer-Use/GuiAssert-Substrate.md` § "Verb mapping" (the row
//! "screen-activity change detection and pixel window detection").
//!
//! # Where the pixels are computed
//!
//! Nowhere in Agent Harbor. Every similarity score, segmentation and window
//! rectangle comes from a GuiAssert vision verb (`vision-compare`,
//! `vision-segment`, `vision-windows`) run through
//! [`ah_desktop_guiassert::GuiAssert`], over either transport. This crate
//! holds only Agent Harbor's **policy** over those results: the change
//! threshold, the keyframe rule, and the mapping of image pixels to desktop
//! coordinates (`desktop = origin + image / scale`, the binding's rule).
//! Agent Harbor has no native SSIM or window detection, so there is no
//! native path to fall back to: these building blocks need the GuiAssert
//! substrate, whichever substrate `ah desktop` itself is set to.
//!
//! # Change rule
//!
//! A frame is a new state when `1 - SSIM` of the most-changed cell of a
//! [`CHANGE_GRID`] grid of tiles, against the last keyframe, exceeds the
//! threshold. That is the same rule GuiAssert's `vision-segment` applies
//! between consecutive frames, so a live capture loop ([`ChangeDetector`])
//! and a recorded video ([`segment_states`]) split a session into the same
//! states under one threshold.

use ah_desktop_guiassert::contract::{ImageRef, VisionSegmentData};
use ah_desktop_guiassert::requests::{SegmentInput, VisionSegmentRequest};
use ah_desktop_guiassert::{GuiAssert, GuiAssertError};

/// The tile grid change detection compares (`--tiles 4x4`): a small change,
/// such as one new line of text, dominates its own cell, where a whole-frame
/// SSIM would smear it away. It matches the grid `vision-segment` scores.
pub const CHANGE_GRID: (u32, u32) = (4, 4);

/// The default change threshold on `1 - SSIM` of the most-changed tile.
///
/// Kept after SDS14 measured the capture cost over a scripted hour
/// (`specs/Screen-Activity-Archive.md` § "Capture cost (SDS14)", "Default
/// sampling parameters"): half of the samples above 0.05 fall below it, and
/// raising it to 0.15 removes only 17 % of the states above it.
/// It is set below GuiAssert's own segmentation default (0.35) because a
/// single new line of text, such as a status label appearing under a form,
/// scores about 0.18 in its tile, and the archive exists to record text.
pub const DEFAULT_CHANGE_THRESHOLD: f64 = 0.1;

/// What can go wrong in a building block.
#[derive(Debug, thiserror::Error)]
pub enum ScreenActivityError {
    /// A threshold outside `[0, 1]`, or not a number.
    #[error("change threshold {0} is not between 0 and 1")]
    InvalidThreshold(f64),
    /// A frame with no pixels, which no comparison can score.
    #[error("frame {path} has no pixels ({width}x{height})")]
    EmptyFrame {
        path: String,
        width: i64,
        height: i64,
    },
    /// `vision-compare --tiles` answered without its tiles: the result breaks
    /// the contract and is not trusted.
    #[error("vision-compare returned no tiles for a tiled comparison")]
    MissingTiles,
    /// The GuiAssert verb itself failed (its error mapping is the binding's).
    #[error(transparent)]
    Vision(#[from] GuiAssertError),
}

fn checked_threshold(threshold: f64) -> Result<f64, ScreenActivityError> {
    if (0.0..=1.0).contains(&threshold) {
        Ok(threshold)
    } else {
        Err(ScreenActivityError::InvalidThreshold(threshold))
    }
}

/// Why a frame was judged a new state, or not.
#[derive(Debug, Clone, PartialEq)]
pub enum ChangeVerdict {
    /// The first frame seen: always a new state.
    First,
    /// The frame's size differs from the keyframe's (a resized display or
    /// window): a new state, decided without a comparison GuiAssert would
    /// refuse.
    Resized,
    /// Compared with the keyframe: `score` is `1 - SSIM` of the most-changed
    /// tile, and `changed` whether it exceeded the threshold.
    Compared { score: f64, changed: bool },
}

impl ChangeVerdict {
    /// Whether the frame is a new state that the archive records.
    pub fn is_new_state(&self) -> bool {
        match self {
            Self::First | Self::Resized => true,
            Self::Compared { changed, .. } => *changed,
        }
    }
}

/// Decides, frame by frame, whether the screen changed enough to record a
/// new state.
///
/// Each frame is compared with the **last keyframe** (the last frame judged
/// a new state), not with the frame before it, so a slow drift that never
/// crosses the threshold between two consecutive frames is still recorded
/// once it has accumulated. An unchanged frame produces no new entry.
#[derive(Debug)]
pub struct ChangeDetector {
    vision: GuiAssert,
    threshold: f64,
    keyframe: Option<ImageRef>,
}

impl ChangeDetector {
    /// A detector over `vision` (any session; the vision verbs touch none)
    /// with `threshold` on `1 - SSIM` of the most-changed tile.
    pub fn new(vision: GuiAssert, threshold: f64) -> Result<Self, ScreenActivityError> {
        Ok(Self {
            vision,
            threshold: checked_threshold(threshold)?,
            keyframe: None,
        })
    }

    /// The last frame judged a new state.
    pub fn keyframe(&self) -> Option<&ImageRef> {
        self.keyframe.as_ref()
    }

    /// Judge `frame`, a capture Agent Harbor made (its `ImageRef` from
    /// `screenshot`); a new state becomes the keyframe.
    ///
    /// A failed comparison leaves the keyframe as it was and returns the
    /// error: the caller decides whether to record the frame anyway.
    pub fn observe(&mut self, frame: &ImageRef) -> Result<ChangeVerdict, ScreenActivityError> {
        if frame.width <= 0 || frame.height <= 0 {
            return Err(ScreenActivityError::EmptyFrame {
                path: frame.path.clone(),
                width: frame.width,
                height: frame.height,
            });
        }
        let verdict = match &self.keyframe {
            None => ChangeVerdict::First,
            Some(key) if (key.width, key.height) != (frame.width, frame.height) => {
                ChangeVerdict::Resized
            }
            Some(key) => {
                let compared =
                    self.vision.vision_compare(&key.path, &frame.path, Some(CHANGE_GRID))?;
                let tiles = compared.tiles.ok_or(ScreenActivityError::MissingTiles)?;
                // Clamped: SSIM can dip below 0 for inverted content, and the
                // score is a fraction of change.
                let score = (1.0 - tiles.min).clamp(0.0, 1.0);
                ChangeVerdict::Compared {
                    score,
                    changed: score > self.threshold,
                }
            }
        };
        if verdict.is_new_state() {
            self.keyframe = Some(frame.clone());
        }
        Ok(verdict)
    }
}

/// Split a recording (a video, or a directory of PNG frames) into its
/// visually distinct states under the same `threshold` as
/// [`ChangeDetector`]. `fps` is the video's sampling rate or the rate the
/// frames were taken at (`None`: GuiAssert's default).
pub fn segment_states(
    vision: &GuiAssert,
    input: SegmentInput,
    fps: Option<f64>,
    threshold: f64,
) -> Result<VisionSegmentData, ScreenActivityError> {
    let request = VisionSegmentRequest {
        input,
        fps,
        scale_width: None,
        threshold: Some(checked_threshold(threshold)?),
    };
    Ok(vision.vision_segment(&request)?)
}

/// A window found in a frame from its pixels alone, placed on the desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenWindow {
    /// Desktop coordinates `[x, y, w, h]`, through the frame's origin and
    /// scale.
    pub desktop_bounds: [f64; 4],
    /// Image pixels of the frame, as GuiAssert reported them.
    pub image_bounds: [i64; 4],
    /// 0–1.
    pub confidence: f64,
    /// The words of the window's title band, with `ocr`.
    pub title: Option<String>,
    /// Every word inside the window in reading order, with `ocr`.
    pub text: Option<String>,
}

/// Find the windows in `frame` (a capture Agent Harbor made) for a surface
/// with no accessibility data: remote desktops, canvas applications,
/// recorded video. With `ocr`, each window carries its title and text, read
/// by GuiAssert's OCR.
pub fn detect_windows(
    vision: &GuiAssert,
    frame: &ImageRef,
    ocr: bool,
) -> Result<Vec<ScreenWindow>, ScreenActivityError> {
    let found = vision.vision_windows(&frame.path, ocr)?;
    Ok(found
        .windows
        .into_iter()
        .map(|w| ScreenWindow {
            desktop_bounds: frame.desktop_rect(w.bbox),
            image_bounds: w.bbox,
            confidence: w.confidence,
            title: w.title_text,
            text: w.text,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_are_fractions() {
        assert!(checked_threshold(0.0).is_ok());
        assert!(checked_threshold(1.0).is_ok());
        assert!(checked_threshold(DEFAULT_CHANGE_THRESHOLD).is_ok());
        for bad in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            assert!(
                matches!(
                    checked_threshold(bad),
                    Err(ScreenActivityError::InvalidThreshold(_))
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn only_compared_frames_below_the_threshold_are_unchanged() {
        assert!(ChangeVerdict::First.is_new_state());
        assert!(ChangeVerdict::Resized.is_new_state());
        assert!(
            ChangeVerdict::Compared {
                score: 0.5,
                changed: true
            }
            .is_new_state()
        );
        assert!(
            !ChangeVerdict::Compared {
                score: 0.0,
                changed: false
            }
            .is_new_state()
        );
    }
}
