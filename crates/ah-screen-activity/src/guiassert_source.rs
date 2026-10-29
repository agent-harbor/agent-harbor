// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`SnapshotSource`] over GuiAssert: `windows`, `tree --window`,
//! `screenshot --window` / display, and `ocr --image`, through the binding,
//! on whichever platform GuiAssert runs (AT-SPI on Linux, AX on macOS, UI
//! Automation on Windows, per GuiAssert's own backends).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Decision: GuiAssert
//! integration" (a subprocess over GuiAssert's contract) and § "Capture
//! building blocks as implemented (SDS15)".
//!
//! Every file GuiAssert reads or writes for a snapshot is in a
//! [`MemoryStaging`] directory (see [`crate::staging`] for why), and every
//! GuiAssert child runs with `TMPDIR` pointed there. Without one, pixels are
//! [`SourceError::Unsupported`] and snapshots are text-only.
//!
//! **Capture protection.** GuiAssert's contract has no field for it. On
//! Linux there is no such mechanism (an X server, or a wlroots compositor's
//! screencopy, hands every pixel it has to any client allowed to capture), so
//! the answer is a known `false`. On macOS (`NSWindow.sharingType`) and
//! Windows (`SetWindowDisplayAffinity`) the answer is not in the contract,
//! so it is `None`, and every window is excluded as an unknown state: the
//! native AX and UI Automation readers in `ah desktop snapshot` read it
//! there instead.

use std::sync::Arc;

use ah_desktop_guiassert::contract::{TreeData, Window};
use ah_desktop_guiassert::requests::{
    CaptureTarget, OcrRequest, OcrSource, TreeScope, VerbCall, WindowsQuery,
};
use ah_desktop_guiassert::{GuiAssert, GuiAssertConfig, GuiAssertError};

use crate::frame::{Placement, RgbaFrame};
use crate::snapshot::{
    CapturedFrame, OcrText, OcrWord, RedactedFrame, SnapshotSource, SourceError,
};
use crate::staging::MemoryStaging;

/// How long one accessibility tree read may take before the window counts
/// as an unknown state. The SDS14 benchmark measured 26–44 ms per
/// `tree --focused`; GuiAssert waits 5 s per AT-SPI call to an application,
/// so a hung application would otherwise stall a capture for seconds per
/// node.
pub const DEFAULT_TREE_TIMEOUT_MS: u64 = 2_000;

/// How long a capture or OCR may take.
pub const DEFAULT_PIXEL_TIMEOUT_MS: u64 = 20_000;

fn source_error(error: GuiAssertError) -> SourceError {
    match error {
        GuiAssertError::TimedOut { .. } => SourceError::Timeout(error.code().to_string()),
        GuiAssertError::CapabilityUnavailable { .. } => {
            SourceError::Unsupported(error.code().to_string())
        }
        // The code only: GuiAssert's messages can name windows.
        other => SourceError::Failed(other.code().to_string()),
    }
}

/// A [`SnapshotSource`] over one GuiAssert session.
#[derive(Debug)]
pub struct GuiAssertSource {
    ga: GuiAssert,
    staging: Option<Arc<MemoryStaging>>,
    tree_timeout_ms: u64,
    pixel_timeout_ms: u64,
    ocr_calls: u64,
    capture_calls: u64,
}

impl GuiAssertSource {
    /// A source over `config` (the CLI transport is the natural one for a
    /// one-shot snapshot; a capture loop uses serve, restarted every 20
    /// requests per the SDS14 decision), bound to `session` (GuiAssert's
    /// `host` when `None`), staging in `staging` (no pixels without one).
    pub fn new(
        config: GuiAssertConfig,
        session: Option<String>,
        staging: Option<Arc<MemoryStaging>>,
    ) -> Self {
        let config = match &staging {
            Some(staging) => config.with_child_env("TMPDIR", staging.path()),
            None => config,
        };
        let ga = GuiAssert::new(config);
        let ga = match session {
            Some(session) => ga.with_session(session),
            None => ga,
        };
        Self {
            ga,
            staging,
            tree_timeout_ms: DEFAULT_TREE_TIMEOUT_MS,
            pixel_timeout_ms: DEFAULT_PIXEL_TIMEOUT_MS,
            ocr_calls: 0,
            capture_calls: 0,
        }
    }

    /// Set the tree read deadline.
    pub fn with_tree_timeout_ms(mut self, ms: u64) -> Self {
        self.tree_timeout_ms = ms.max(1);
        self
    }

    /// How many OCR verbs this source has run (SAA-AREQ3 evidence: an
    /// accessible window is read without one).
    pub fn ocr_calls(&self) -> u64 {
        self.ocr_calls
    }

    /// How many captures (window or display) this source has taken.
    pub fn capture_calls(&self) -> u64 {
        self.capture_calls
    }

    /// The binding (for the vision verbs of change detection).
    pub fn binding(&self) -> &GuiAssert {
        &self.ga
    }

    /// The staging directory, when there is one.
    pub fn staging(&self) -> Option<&Arc<MemoryStaging>> {
        self.staging.as_ref()
    }

    fn staging_or_unsupported(&self) -> Result<&MemoryStaging, SourceError> {
        self.staging.as_deref().ok_or_else(|| {
            SourceError::Unsupported("no memory-backed staging directory for pixels".into())
        })
    }

    fn capture(&mut self, target: CaptureTarget) -> Result<CapturedFrame, SourceError> {
        self.capture_calls += 1;
        let staging = self.staging_or_unsupported()?;
        let out = staging.file("png");
        let call = VerbCall::screenshot(&out.path().display().to_string(), &target)
            .with_timeout_ms(self.pixel_timeout_ms);
        let image = self
            .ga
            .call_typed::<ah_desktop_guiassert::contract::ImageData>(&call)
            .map_err(source_error)?
            .image;
        // Into memory and off the staging directory at once.
        let bytes = out
            .take()
            .map_err(|e| SourceError::Failed(format!("reading the capture: {}", e.kind())))?;
        let frame = RgbaFrame::decode_png(&bytes)
            .map_err(|e| SourceError::Failed(format!("decoding the capture: {e}")))?;
        if (i64::from(frame.width), i64::from(frame.height)) != (image.width, image.height) {
            return Err(SourceError::Failed(
                "the capture's size differs from GuiAssert's report".into(),
            ));
        }
        Ok(CapturedFrame {
            frame,
            placement: Placement {
                origin: image.origin,
                scale: image.scale,
            },
        })
    }
}

impl SnapshotSource for GuiAssertSource {
    fn windows(&mut self) -> Result<Vec<Window>, SourceError> {
        // Every layer: an override-redirect window (another application's
        // menu or tooltip, layer 1) over the captured one is in its pixels
        // and must be blanked like any other window in front.
        let query = WindowsQuery {
            all_layers: true,
            ..WindowsQuery::default()
        };
        Ok(self.ga.windows(&query).map_err(source_error)?.windows)
    }

    fn window_tree(&mut self, window: &Window, max_nodes: u32) -> Result<TreeData, SourceError> {
        let call = VerbCall::tree(&TreeScope::Window(window.id.clone()), None, Some(max_nodes))
            .with_timeout_ms(self.tree_timeout_ms);
        self.ga.call_typed::<TreeData>(&call).map_err(source_error)
    }

    fn capture_window(&mut self, window: &Window) -> Result<CapturedFrame, SourceError> {
        self.capture(CaptureTarget::Window(window.id.clone()))
    }

    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError> {
        self.capture(CaptureTarget::PrimaryDisplay)
    }

    fn ocr(&mut self, frame: &RedactedFrame) -> Result<OcrText, SourceError> {
        let staging = self.staging_or_unsupported()?;
        let input = staging.file("png");
        let png = frame
            .encode_png()
            .map_err(|e| SourceError::Failed(format!("encoding for OCR: {e}")))?;
        input
            .write(&png)
            .map_err(|e| SourceError::Failed(format!("staging for OCR: {}", e.kind())))?;
        self.ocr_calls += 1;
        let call = VerbCall::ocr(&OcrRequest {
            source: OcrSource::Image(input.path().display().to_string()),
            languages: vec!["eng".into()],
        })
        .with_timeout_ms(self.pixel_timeout_ms);
        let data = self
            .ga
            .call_typed::<ah_desktop_guiassert::contract::OcrData>(&call)
            .map_err(source_error)?;
        drop(input);
        // Word boxes are pixels of the staged image, whose origin GuiAssert
        // reports as 0,0: place them through the frame's own placement.
        let placement = frame.placement();
        let scale = if placement.scale > 0.0 {
            placement.scale
        } else {
            1.0
        };
        let words = data
            .words
            .iter()
            .map(|w| OcrWord {
                text: w.text.clone(),
                confidence: w.confidence,
                bounds: [
                    placement.origin[0] as f64 + w.bbox[0] as f64 / scale,
                    placement.origin[1] as f64 + w.bbox[1] as f64 / scale,
                    w.bbox[2] as f64 / scale,
                    w.bbox[3] as f64 / scale,
                ],
            })
            .collect();
        Ok(OcrText {
            text: data.text,
            words,
        })
    }

    fn capture_protected(&mut self, _window: &Window) -> Option<bool> {
        // See the module documentation.
        if cfg!(target_os = "linux") {
            Some(false)
        } else {
            None
        }
    }
}
