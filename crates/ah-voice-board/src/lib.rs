// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The voice endpoint service for small Linux boards, in VAD-forward mode
//! (`specs/Voice-Apps.md` § "Endpoints too slow for a spotter", § Health,
//! § Device classes, § Endpoint configuration; milestone VA-I10).
//!
//! - [`capture`]: 20 ms frames from the USB microphone (`arecord`) or from a
//!   WAV fixture ([`capture::FileCapture`]).
//! - [`vad`]: the [`vad::Vad`] trait and its deterministic energy backend.
//! - [`segmenter`]: speech segments, cut into chunks of at most 5 s.
//! - [`duplex`]: half duplex while the board plays sound of its own.
//! - [`link`]: the signed link to the hub, the https rule, and pairing.
//! - [`tls`]: the HTTP agent, with the TLS the hub link decides.
//! - [`device`]: the temperature and Wi-Fi facts of the heartbeat.
//! - [`capability`]: what the board can honour of `takeover` and
//!   `spoken_line`, and the notes for what it cannot.
//! - [`install`]: the board's one folder and one user unit, and their removal.
//! - [`service`]: the loop that ties them together.

pub mod capability;
pub mod capture;
pub mod device;
pub mod duplex;
pub mod install;
pub mod link;
pub mod segmenter;
pub mod service;
pub mod tls;
pub mod vad;

use std::path::Path;

use capture::{Capture, FRAME_SAMPLES};
use segmenter::{Chunk, Params, Segmenter};
use vad::Vad;

/// The segments `capture` gives with `vad`, without any hub: the chunks in
/// order. This is what a fixture run compares between a build host and the
/// board.
pub fn fixture_chunks(
    capture: &mut dyn Capture,
    vad: &mut dyn Vad,
) -> Result<Vec<Chunk>, capture::CaptureError> {
    let mut segmenter = Segmenter::new(Params::default());
    let mut frame = [0i16; FRAME_SAMPLES];
    let mut at = 0u64;
    let mut out = Vec::new();
    while capture.read_frame(&mut frame)? {
        let speech = vad.is_speech(&frame);
        out.extend(segmenter.push(at, &frame, speech));
        at += FRAME_SAMPLES as u64;
    }
    out.extend(segmenter.close());
    Ok(out)
}

/// The board's own folder (§ Device classes, small boards: one folder under
/// the board user's home), unless `--state-dir` names another.
pub fn default_state_dir(home: &Path) -> std::path::PathBuf {
    home.join("ah-voice-board")
}
