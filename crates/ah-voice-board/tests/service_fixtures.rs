// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The board service on fixture audio (milestone VA-I10; `specs/Voice-Apps.md`
//! § "Endpoints too slow for a spotter", § Health, § Device classes).
//!
//! Every input is a WAV fixture written by the test (tone bursts and
//! silence at known times) and read through `FileCapture`, the same path a
//! board's fixture run takes; no microphone is opened and nothing plays.
//!
//! # Mocks
//!
//! `RecordingLink` stands in for the hub. It records what the service sends
//! and answers from a script. These tests pin the service's own decisions
//! (segment boundaries, chunking, half duplex, the listening gates, the beat
//! body, no queue on failure) frame-exactly, which needs a hub whose answers
//! and failures the test controls. The real hub, over real signed HTTP, is
//! `ah-cli/tests/voice_board_vad_forward.rs`.

use std::path::Path;

use ah_voice_board::capability::Capabilities;
use ah_voice_board::capture::{FRAME_SAMPLES, FileCapture, write_fixture};
use ah_voice_board::device::DeviceProbe;
use ah_voice_board::duplex::{HalfDuplex, RESUME_TAIL_FRAMES};
use ah_voice_board::link::{HubLink, LinkError, NEEDS_HTTPS};
use ah_voice_board::segmenter::spans;
use ah_voice_board::service::{NEEDS_VAD_FORWARD, Service};
use ah_voice_board::vad::EnergyVad;
use ah_voice_endpoint::config::{
    ConfigAnswer, EchoCancel, EndpointEntry, Listening, Takeover, answer_version,
};
use ah_voice_endpoint::heartbeat::{Heartbeat, HeartbeatAck, ListeningState, MAX_TEXT_BYTES};
use ah_voice_endpoint::segment::{ChunkPlace, MAX_CHUNK_SAMPLES, samples_to_ms};

const RATE: usize = 16_000;

/// `secs` of silence.
fn silence(secs: f64) -> Vec<i16> {
    vec![0; (secs * RATE as f64) as usize]
}

/// `secs` of a 440 Hz tone at about -15 dBFS: speech to the energy VAD.
fn tone(secs: f64) -> Vec<i16> {
    (0..(secs * RATE as f64) as usize)
        .map(|i| {
            let t = i as f64 / RATE as f64;
            (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i16
        })
        .collect()
}

fn fixture(dir: &Path, name: &str, parts: &[Vec<i16>]) -> std::path::PathBuf {
    let path = dir.join(name);
    write_fixture(&path, &parts.concat()).unwrap();
    path
}

fn frames(path: &Path) -> Vec<[i16; FRAME_SAMPLES]> {
    use ah_voice_board::capture::Capture as _;
    let mut c = FileCapture::open(path, false).unwrap();
    let mut out = Vec::new();
    let mut f = [0i16; FRAME_SAMPLES];
    while c.read_frame(&mut f).unwrap() {
        out.push(f);
    }
    out
}

#[derive(Default)]
struct RecordingLink {
    chunks: Vec<(ChunkPlace, Vec<i16>)>,
    beats: Vec<Heartbeat>,
    config_reads: usize,
    entry: EndpointEntry,
    /// Fail the chunk with this (segment, chunk).
    fail_chunk: Option<(u64, u32)>,
    attempts: Vec<(u64, u32)>,
}

impl RecordingLink {
    fn with(entry: EndpointEntry) -> Self {
        Self {
            entry,
            ..Self::default()
        }
    }
}

impl HubLink for RecordingLink {
    fn send_chunk(&mut self, place: &ChunkPlace, samples: &[i16]) -> Result<(), LinkError> {
        self.attempts.push((place.segment, place.chunk));
        if self.fail_chunk == Some((place.segment, place.chunk)) {
            return Err(LinkError::Unreachable("scripted".into()));
        }
        self.chunks.push((place.clone(), samples.to_vec()));
        Ok(())
    }

    fn heartbeat(&mut self, beat: &Heartbeat) -> Result<HeartbeatAck, LinkError> {
        self.beats.push(beat.clone());
        Ok(HeartbeatAck {
            config_version: answer_version(&self.entry, &[]),
        })
    }

    fn config(&mut self) -> Result<ConfigAnswer, LinkError> {
        self.config_reads += 1;
        Ok(ConfigAnswer::new(self.entry.clone(), vec![]))
    }
}

fn vad_forward() -> EndpointEntry {
    EndpointEntry {
        listening: Some(Listening::VadForward),
        ..EndpointEntry::default()
    }
}

fn service(entry: EndpointEntry, https: bool, duplex: HalfDuplex) -> Service<RecordingLink> {
    let mut s = Service::new(
        RecordingLink::with(entry),
        Box::<EnergyVad>::default(),
        duplex,
        DeviceProbe::none(),
        https,
    );
    s.refresh_config().unwrap();
    s
}

fn run(s: &mut Service<RecordingLink>, path: &Path) {
    for f in frames(path) {
        s.step(&f);
    }
    s.finish();
}

/// (segment, start ms, end ms) of what the link received.
/// Spans come from the chunks' start times, relative to the first chunk's.
fn sent_spans(link: &RecordingLink) -> Vec<(u64, u64, u64)> {
    let mut out: Vec<(u64, u64, u64)> = Vec::new();
    let Some(origin) = link.chunks.first().map(|(p, _)| p.start) else {
        return out;
    };
    for (p, s) in &link.chunks {
        let rel = (p.start - origin).num_milliseconds() as u64;
        let end = rel + samples_to_ms(s.len() as u64);
        match out.last_mut() {
            Some(last) if last.0 == p.segment => last.2 = end,
            _ => out.push((p.segment, rel, end)),
        }
    }
    out
}

#[test]
fn bursts_give_segments_with_pre_roll_and_hangover() {
    let dir = tempfile::tempdir().unwrap();
    // 1 s quiet, 2 s speech, 1 s quiet, 0.5 s speech, 2 s quiet.
    let parts = [
        silence(1.0),
        tone(2.0),
        silence(1.0),
        tone(0.5),
        silence(2.0),
    ];
    let path = fixture(dir.path(), "bursts.wav", &parts);
    // The segment opens on the third speech frame and starts 13 frames
    // earlier (10 of pre-roll); it closes on the 15th quiet frame, which it
    // keeps. 20 ms frames: speech 1.000-3.000 s gives 0.800-3.300 s;
    // speech 4.000-4.500 s gives 3.800-4.800 s.
    let mut capture = FileCapture::open(&path, false).unwrap();
    let chunks = ah_voice_board::fixture_chunks(&mut capture, &mut EnergyVad::default()).unwrap();
    let ms: Vec<_> = spans(&chunks)
        .into_iter()
        .map(|(s, a, b)| (s, samples_to_ms(a), samples_to_ms(b)))
        .collect();
    assert_eq!(ms, vec![(0, 800, 3300), (1, 3800, 4800)]);

    // The service sends exactly those, one final chunk each.
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    run(&mut s, &path);
    let link = s.link();
    assert_eq!(link.chunks.len(), 2);
    assert!(link.chunks.iter().all(|(p, _)| p.chunk == 0 && p.last));
    assert_eq!(
        (link.chunks[1].0.start - link.chunks[0].0.start).num_milliseconds(),
        3000
    );
    assert_eq!(sent_spans(link), vec![(0, 0, 2500), (1, 3000, 4000)]);
    // The audio sent is the fixture's own samples.
    let all = parts.concat();
    assert_eq!(link.chunks[0].1[..], all[800 * 16..3300 * 16]);
    assert_eq!(link.chunks[1].1[..], all[3800 * 16..4800 * 16]);
}

#[test]
fn a_long_segment_goes_in_chunks_of_at_most_5_s() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "long.wav", &[tone(12.0), silence(1.0)]);
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    run(&mut s, &path);
    let c = &s.link().chunks;
    let shape: Vec<_> = c.iter().map(|(p, a)| (p.segment, p.chunk, a.len(), p.last)).collect();
    // Speech 0-12 s, closing 15 frames into the quiet: 12.300 s in all.
    assert_eq!(
        shape,
        vec![
            (0, 0, MAX_CHUNK_SAMPLES, false),
            (0, 1, MAX_CHUNK_SAMPLES, false),
            (0, 2, 115 * FRAME_SAMPLES, true),
        ]
    );
    assert_eq!((c[1].0.start - c[0].0.start).num_milliseconds(), 5000);
    assert_eq!((c[2].0.start - c[0].0.start).num_milliseconds(), 10_000);
}

#[test]
fn nothing_is_heard_while_the_board_plays() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "speech.wav", &[tone(6.0), silence(1.0)]);
    let frames = frames(&path);
    let duplex = HalfDuplex::default();
    let mut s = service(vad_forward(), true, duplex.clone());
    let mut guard = None;
    for (i, f) in frames.iter().enumerate() {
        if i == 100 {
            guard = Some(duplex.begin_playback());
        }
        if i == 150 {
            guard = None;
        }
        if i == 120 {
            let beat = s.beat_body();
            assert_eq!(beat.listening, ListeningState::Playing);
            // Frames 0-99 were heard; none of the playback's.
            assert_eq!(beat.frames, 100);
        }
        s.step(f);
    }
    drop(guard);
    s.finish();
    let c = &s.link().chunks;
    // The open segment ends at playback's start, sent truncated: frames 0-99.
    assert_eq!(c[0].0.segment, 0);
    assert!(c[0].0.last);
    assert_eq!(c[0].1.len(), 100 * FRAME_SAMPLES);
    // Listening resumes 13 frames after playback ends (frame 163); the new
    // segment's pre-roll holds nothing from before.
    assert_eq!(c[1].0.segment, 1);
    let gap = (c[1].0.start - c[0].0.start).num_milliseconds();
    assert_eq!(gap, (150 + i64::from(RESUME_TAIL_FRAMES)) * 20);
    assert_eq!(
        s.counters.frames_dropped_playing,
        50 + u64::from(RESUME_TAIL_FRAMES)
    );
    // No chunk holds a sample from frames 100-162: segment 1 is frames
    // 163-314 (speech to frame 299, then the hangover), in one chunk.
    assert_eq!(c.len(), 2);
    assert_eq!(c[1].1.len(), 152 * FRAME_SAMPLES);
}

#[test]
fn the_default_entry_never_sends_speech() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "speech.wav", &[tone(3.0), silence(1.0)]);
    // The default entry (spotter), and an explicit one.
    for entry in [
        EndpointEntry::default(),
        EndpointEntry {
            listening: Some(Listening::Spotter),
            ..EndpointEntry::default()
        },
    ] {
        let explicit = entry.listening.is_some();
        let mut s = service(entry, true, HalfDuplex::default());
        run(&mut s, &path);
        assert!(s.link().chunks.is_empty());
        let beat = s.beat_body();
        assert_eq!(beat.listening, ListeningState::Off);
        assert_eq!(beat.cannot_listen.as_deref(), Some(NEEDS_VAD_FORWARD));
        assert_eq!(beat.frames, 0);
        assert_eq!(beat.notes.iter().any(|n| n.key == "listening"), explicit);
    }
    // Negative control: the same fixture with vad-forward is sent.
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    run(&mut s, &path);
    assert_eq!(s.link().chunks.len(), 1);
}

#[test]
fn a_plain_http_hub_gets_no_speech() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "speech.wav", &[tone(3.0), silence(1.0)]);
    let mut s = service(vad_forward(), false, HalfDuplex::default());
    run(&mut s, &path);
    assert!(s.link().attempts.is_empty());
    let beat = s.beat_body();
    assert_eq!(beat.listening, ListeningState::Off);
    assert_eq!(beat.cannot_listen.as_deref(), Some(NEEDS_HTTPS));
}

#[test]
fn an_unreachable_hub_loses_the_segment_and_keeps_no_queue() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(
        dir.path(),
        "two.wav",
        &[tone(7.0), silence(1.0), tone(1.0), silence(1.0)],
    );
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    s.link_mut().fail_chunk = Some((0, 0));
    run(&mut s, &path);
    // Segment 0's first chunk fails; its second is never tried; segment 1 is
    // sent as usual, and nothing of segment 0 is sent later.
    assert_eq!(s.link().attempts, vec![(0, 0), (1, 0)]);
    assert_eq!(s.link().chunks.len(), 1);
    assert_eq!(s.link().chunks[0].0.segment, 1);
    assert_eq!(s.counters.chunks_dropped, 2);
}

#[test]
fn the_beat_carries_levels_and_no_audio_and_rereads_a_changed_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(dir.path(), "half.wav", &[silence(1.0), tone(1.0)]);
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    assert_eq!(s.link().config_reads, 1);
    run(&mut s, &path);
    s.beat().unwrap();
    let beat = s.link().beats[0].clone();
    assert_eq!(beat.listening, ListeningState::On);
    assert_eq!(beat.frames, 100);
    assert_eq!(beat.level_p50_dbfs, Some(-96.0));
    let p95 = beat.level_p95_dbfs.unwrap();
    assert!((p95 + 15.1).abs() < 0.5, "{p95}");
    assert_eq!(beat.last_spotter_hit, None);
    assert!(beat.notes.is_empty());
    // The beat's JSON names no audio.
    let json = serde_json::to_string(&beat).unwrap();
    assert!(
        !json.contains("audio") && !json.contains("samples"),
        "{json}"
    );
    // The counters reset with each beat.
    s.beat().unwrap();
    assert_eq!(s.link().beats[1].frames, 0);
    // Same version: no read. A changed entry: read once, and noted.
    assert_eq!(s.link().config_reads, 1);
    s.link_mut().entry.echo_cancel = Some(EchoCancel::Software);
    s.beat().unwrap();
    assert_eq!(s.link().config_reads, 2);
    assert_eq!(s.entry().unwrap().echo_cancel, Some(EchoCancel::Software));
    s.beat().unwrap();
    assert_eq!(s.link().beats[3].notes[0].key, "echo_cancel");
    // An entry switched to spotter stops listening.
    s.link_mut().entry.listening = Some(Listening::Spotter);
    s.beat().unwrap();
    assert_eq!(s.beat_body().listening, ListeningState::Off);
}

#[test]
fn a_listed_takeover_the_board_cannot_use_is_reported_in_the_beat() {
    let entry = EndpointEntry {
        takeover: Some(vec![Takeover::Cec]),
        ..vad_forward()
    };
    let mut s = service(entry.clone(), true, HalfDuplex::default());
    s.beat().unwrap();
    let keys: Vec<String> = s.link().beats[0].notes.iter().map(|n| n.key.clone()).collect();
    assert_eq!(keys, ["takeover.cec"]);
    // Negative control: on a board with a CEC adapter there is nothing to say.
    let mut s = service(entry, true, HalfDuplex::default()).with_capabilities(Capabilities {
        cec_adapter: true,
        ..Capabilities::none()
    });
    s.beat().unwrap();
    assert!(s.link().beats[0].notes.is_empty());
}

#[test]
fn the_same_fixture_gives_the_same_segments_every_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = fixture(
        dir.path(),
        "mixed.wav",
        &[
            silence(0.3),
            tone(0.7),
            silence(0.25),
            tone(0.4),
            silence(0.5),
            tone(6.0),
        ],
    );
    let once = |p: &Path| {
        let mut c = FileCapture::open(p, false).unwrap();
        ah_voice_board::fixture_chunks(&mut c, &mut EnergyVad::default()).unwrap()
    };
    let a = once(&path);
    assert_eq!(a, once(&path));
    // The 250 ms gap is inside the 300 ms hangover, so the first two bursts
    // are one segment (frames 5-97). The 500 ms gap closes it; the third
    // burst opens a new one, whose pre-roll reaches back to the close
    // (frame 98) and which runs to the fixture's end, with its last partial
    // frame padded. The bursts' edges fall mid-frame, so a frame half
    // tone and half silence counts as speech.
    let spans: Vec<_> = spans(&a)
        .into_iter()
        .map(|(s, a, b)| (s, samples_to_ms(a), samples_to_ms(b)))
        .collect();
    assert_eq!(spans, vec![(0, 100, 1960), (1, 1960, 8160)]);
}

#[test]
fn a_long_capture_error_is_cut_to_what_the_hub_accepts() {
    let mut s = service(vad_forward(), true, HalfDuplex::default());
    s.set_capture_failure(Some(format!("arecord: {}", "x".repeat(4 * MAX_TEXT_BYTES))));
    let beat = s.beat_body();
    assert_eq!(beat.check(), Ok(()));
    let said = beat.cannot_listen.expect("the failure is reported");
    assert_eq!(said.len(), MAX_TEXT_BYTES);
    assert!(said.starts_with("arecord: x"));
    // Negative control: a short one is sent as it is.
    s.set_capture_failure(Some("arecord: no such device".into()));
    assert_eq!(
        s.beat_body().cannot_listen.as_deref(),
        Some("arecord: no such device")
    );
}
