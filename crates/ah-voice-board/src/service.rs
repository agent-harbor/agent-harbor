// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The endpoint service in VAD-forward mode (`specs/Voice-Apps.md` §
//! "Endpoints too slow for a spotter", § Health, § Device classes).
//!
//! Per frame: drop it while sound of the board's own plays (half duplex),
//! run the VAD, cut segments, and send each chunk to the hub as it
//! completes. Every 30 s: a heartbeat; when its `configVersion` differs from
//! the entry held, read the entry again.
//!
//! The service listens only when its entry says `listening = "vad-forward"`
//! and the hub is reached over https (or loopback). Otherwise it does not
//! listen, sends no audio, and says why in every heartbeat: the default
//! entry (`spotter`) never makes a board send speech.
//!
//! An unreachable hub loses the chunk and the rest of its segment; nothing
//! is queued (§ The rolling buffer, "An unreachable hub").

use std::sync::mpsc;
use std::time::{Duration, Instant};

use ah_voice_endpoint::config::{EchoCancel, EndpointEntry, Listening};
use ah_voice_endpoint::heartbeat::{
    self, Heartbeat, ListeningState, RegistryNote, level_percentiles,
};
use ah_voice_endpoint::segment::{ChunkPlace, SAMPLE_RATE};
use chrono::{DateTime, Utc};

use crate::capability::{self, Capabilities};
use crate::capture::{Capture, FRAME_SAMPLES};
use crate::device::DeviceProbe;
use crate::duplex::{HalfDuplex, RESUME_TAIL_FRAMES};
use crate::link::{HubLink, LinkError, NEEDS_HTTPS};
use crate::segmenter::{Chunk, Params, Segmenter};
use crate::vad::{Vad, frame_dbfs};

/// Why the board does not listen with an entry other than `vad-forward`.
pub const NEEDS_VAD_FORWARD: &str =
    "this board cannot run the spotter; listening needs listening = \"vad-forward\"";

/// What the service has done, for logs and tests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counters {
    pub chunks_sent: u64,
    pub chunks_dropped: u64,
    pub frames_dropped_playing: u64,
    pub beats_sent: u64,
    pub beats_failed: u64,
    pub config_reads: u64,
}

/// The service, driven frame by frame ([`Service::step`]) or by
/// [`Service::run`].
pub struct Service<L: HubLink> {
    link: L,
    vad: Box<dyn Vad>,
    segmenter: Segmenter,
    duplex: HalfDuplex,
    probe: DeviceProbe,
    capabilities: Capabilities,
    hub_allows_vad_forward: bool,
    started: Instant,
    listening_since: DateTime<Utc>,
    samples_seen: u64,
    tail: u32,
    playing_since_beat: bool,
    frames_since_beat: u64,
    levels: Vec<f32>,
    entry: Option<EndpointEntry>,
    config_version: Option<String>,
    capture_failure: Option<String>,
    broken_segment: Option<u64>,
    pub counters: Counters,
}

impl<L: HubLink> Service<L> {
    /// A service sending to `link`. `hub_allows_vad_forward` is
    /// [`crate::link::HubUrl::allows_vad_forward`] of the hub it reaches.
    pub fn new(
        link: L,
        vad: Box<dyn Vad>,
        duplex: HalfDuplex,
        probe: DeviceProbe,
        hub_allows_vad_forward: bool,
    ) -> Self {
        Self {
            link,
            vad,
            segmenter: Segmenter::new(Params::default()),
            duplex,
            probe,
            capabilities: Capabilities::none(),
            hub_allows_vad_forward,
            started: Instant::now(),
            listening_since: Utc::now(),
            samples_seen: 0,
            tail: 0,
            playing_since_beat: false,
            frames_since_beat: 0,
            levels: Vec::new(),
            entry: None,
            config_version: None,
            capture_failure: None,
            broken_segment: None,
            counters: Counters::default(),
        }
    }

    pub fn link(&self) -> &L {
        &self.link
    }

    pub fn link_mut(&mut self) -> &mut L {
        &mut self.link
    }

    /// The entry held (none before the first read).
    pub fn entry(&self) -> Option<&EndpointEntry> {
        self.entry.as_ref()
    }

    /// Why the board does not listen now, or `None` while it listens.
    pub fn cannot_listen(&self) -> Option<String> {
        if let Some(f) = &self.capture_failure {
            return Some(f.clone());
        }
        match self.entry.as_ref().map(EndpointEntry::listening) {
            None => Some("the endpoint's entry has not been read from the hub".into()),
            Some(Listening::Spotter) => Some(NEEDS_VAD_FORWARD.into()),
            Some(Listening::VadForward) if !self.hub_allows_vad_forward => Some(NEEDS_HTTPS.into()),
            Some(Listening::VadForward) => None,
        }
    }

    /// The keys of the entry the board cannot honour.
    /// The board's facts for `takeover` and `spoken_line` (none by default:
    /// a fixture run has no CEC adapter, player, screen or outputs).
    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn notes(&self) -> Vec<RegistryNote> {
        let mut notes = Vec::new();
        let Some(entry) = &self.entry else {
            return notes;
        };
        if entry.listening() == Listening::Spotter && entry.listening.is_some() {
            notes.push(RegistryNote {
                key: "listening".into(),
                reason: NEEDS_VAD_FORWARD.into(),
            });
        }
        if let Some(ec @ (EchoCancel::Platform | EchoCancel::Software)) = entry.echo_cancel {
            notes.push(RegistryNote {
                key: "echo_cancel".into(),
                reason: format!(
                    "{} echo cancellation is not available on this board; it stays half duplex",
                    if ec == EchoCancel::Platform {
                        "platform"
                    } else {
                        "software"
                    }
                ),
            });
        }
        notes.extend(capability::notes(entry, &self.capabilities));
        notes
    }

    /// Read the entry from the hub. A refused or unreachable read keeps the
    /// entry held.
    pub fn refresh_config(&mut self) -> Result<(), LinkError> {
        let answer = self.link.config()?;
        self.counters.config_reads += 1;
        let was_listening = self.cannot_listen().is_none();
        self.entry = Some(answer.entry);
        self.config_version = Some(answer.config_version);
        if was_listening && self.cannot_listen().is_some() {
            self.stop_listening();
        }
        Ok(())
    }

    /// Capture failed (or recovered, with `None`).
    pub fn set_capture_failure(&mut self, failure: Option<String>) {
        self.capture_failure = failure;
        if self.capture_failure.is_some() {
            self.stop_listening();
        }
    }

    /// Listening stopped: the open segment is ended where it is and the
    /// pre-roll forgotten.
    fn stop_listening(&mut self) {
        if let Some(chunk) = self.segmenter.close() {
            self.send(chunk);
        }
    }

    fn send(&mut self, chunk: Chunk) {
        if self.broken_segment == Some(chunk.segment) {
            self.counters.chunks_dropped += 1;
            return;
        }
        let offset_ms = (chunk.start_sample * 1000 / u64::from(SAMPLE_RATE)) as i64;
        let place = ChunkPlace {
            segment: chunk.segment,
            chunk: chunk.chunk,
            start: self.listening_since + chrono::Duration::milliseconds(offset_ms),
            last: chunk.last,
        };
        match self.link.send_chunk(&place, &chunk.samples) {
            Ok(()) => self.counters.chunks_sent += 1,
            Err(_) => {
                // No queue: the rest of this segment is dropped too.
                self.counters.chunks_dropped += 1;
                self.broken_segment = Some(chunk.segment);
            }
        }
    }

    /// One captured frame.
    pub fn step(&mut self, frame: &[i16]) {
        let start = self.samples_seen;
        self.samples_seen += frame.len() as u64;
        if self.cannot_listen().is_some() {
            return;
        }
        if self.duplex.playing() {
            if self.segmenter.is_open() || self.tail == 0 {
                self.stop_listening();
            }
            self.tail = RESUME_TAIL_FRAMES;
            self.playing_since_beat = true;
            self.counters.frames_dropped_playing += 1;
            return;
        }
        if self.tail > 0 {
            self.tail -= 1;
            self.counters.frames_dropped_playing += 1;
            return;
        }
        self.frames_since_beat += 1;
        self.levels.push(frame_dbfs(frame));
        let speech = self.vad.is_speech(frame);
        for chunk in self.segmenter.push(start, frame, speech) {
            self.send(chunk);
        }
    }

    /// The input ended (a fixture): close the open segment.
    pub fn finish(&mut self) {
        self.stop_listening();
    }

    /// The heartbeat as it would be sent now.
    pub fn beat_body(&mut self) -> Heartbeat {
        let cannot_listen = self.cannot_listen();
        let listening = if cannot_listen.is_some() {
            ListeningState::Off
        } else if self.duplex.playing() || self.tail > 0 || self.playing_since_beat {
            ListeningState::Playing
        } else {
            ListeningState::On
        };
        let mut beat = Heartbeat::new(
            self.started.elapsed().as_secs(),
            listening,
            self.frames_since_beat,
        );
        beat.cannot_listen = cannot_listen;
        if let Some((p50, p95)) = level_percentiles(&mut self.levels) {
            beat.level_p50_dbfs = Some(p50);
            beat.level_p95_dbfs = Some(p95);
        }
        beat.temperature_c = self.probe.temperature_c();
        beat.rssi_dbm = self.probe.rssi_dbm();
        beat.notes = self.notes();
        // The hub refuses a beat over its bounds; a capture error can be long.
        beat.bound_texts();
        beat
    }

    /// Send a heartbeat; read the entry again if the hub says it changed.
    pub fn beat(&mut self) -> Result<(), LinkError> {
        let body = self.beat_body();
        self.frames_since_beat = 0;
        self.levels.clear();
        self.playing_since_beat = self.duplex.playing() || self.tail > 0;
        match self.link.heartbeat(&body) {
            Ok(ack) => {
                self.counters.beats_sent += 1;
                if self.config_version.as_deref() != Some(ack.config_version.as_str()) {
                    // A failed read keeps the entry; the next beat retries.
                    let _ = self.refresh_config();
                }
                Ok(())
            }
            Err(e) => {
                self.counters.beats_failed += 1;
                Err(e)
            }
        }
    }

    /// Run on `capture` until it ends: frames on a capture thread, beats every
    /// `beat_every` on this one. A capture that fails is reported in the
    /// beats and retried after `retry_capture` with a fresh one from
    /// `reopen`, which returns `None` for an input that is over (a fixture).
    pub fn run(
        &mut self,
        mut capture: Box<dyn Capture>,
        beat_every: Duration,
        retry_capture: Duration,
        mut reopen: impl FnMut() -> Option<Result<Box<dyn Capture>, String>>,
    ) {
        // Not listening until the entry is read; a failed read is retried
        // by the next beat.
        let _ = self.refresh_config();
        let mut next_beat = Instant::now() + beat_every;
        loop {
            let (tx, rx) = mpsc::sync_channel::<[i16; FRAME_SAMPLES]>(256);
            let reader = std::thread::spawn(move || {
                let mut frame = [0i16; FRAME_SAMPLES];
                loop {
                    match capture.read_frame(&mut frame) {
                        Ok(true) => {
                            if tx.send(frame).is_err() {
                                return None;
                            }
                        }
                        Ok(false) => return None,
                        Err(e) => return Some(e.to_string()),
                    }
                }
            });
            loop {
                let wait = next_beat.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(frame) => self.step(&frame),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if Instant::now() >= next_beat {
                    let _ = self.beat();
                    next_beat += beat_every;
                }
            }
            self.finish();
            let failure =
                reader.join().unwrap_or_else(|_| Some("the capture thread panicked".into()));
            match failure {
                None => {
                    // The input is over (a fixture): one last beat.
                    let _ = self.beat();
                    if let Some(Ok(next)) = reopen() {
                        capture = next;
                        continue;
                    }
                    return;
                }
                Some(failure) => {
                    // Keep beating with the reason, and keep trying: a board
                    // that cannot listen says so rather than going quiet.
                    self.set_capture_failure(Some(failure));
                    loop {
                        let retry_at = Instant::now() + retry_capture;
                        loop {
                            let now = Instant::now();
                            if now >= next_beat {
                                let _ = self.beat();
                                next_beat += beat_every;
                            }
                            if now >= retry_at {
                                break;
                            }
                            std::thread::sleep(
                                next_beat.min(retry_at).saturating_duration_since(Instant::now()),
                            );
                        }
                        match reopen() {
                            None => return,
                            Some(Ok(next)) => {
                                self.set_capture_failure(None);
                                capture = next;
                                break;
                            }
                            Some(Err(e)) => self.set_capture_failure(Some(e)),
                        }
                    }
                }
            }
        }
    }
}

/// The default beat interval.
pub fn beat_interval() -> Duration {
    Duration::from_secs(heartbeat::INTERVAL_SECS)
}
