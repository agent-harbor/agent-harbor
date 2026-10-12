// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `--wake <name>`: sherpa-onnx keyword spotting (zipformer gigaspeech 3.3M)
//! with an utterance-initial rule, before a call is opened.

use crate::backends::SAMPLE_RATE;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

// --- SentencePiece unigram tokenizer, read straight from bpe.model ---------

fn varint(b: &[u8], i: &mut usize) -> u64 {
    let mut v = 0u64;
    let mut s = 0;
    loop {
        let x = b[*i];
        *i += 1;
        v |= ((x & 0x7f) as u64) << s;
        if x < 0x80 {
            return v;
        }
        s += 7;
    }
}

fn load_pieces(path: &Path) -> anyhow::Result<HashMap<String, f32>> {
    let b = std::fs::read(path)?;
    let mut out = HashMap::new();
    let mut i = 0;
    while i < b.len() {
        let key = varint(&b, &mut i);
        let (field, wt) = (key >> 3, key & 7);
        match wt {
            0 => {
                varint(&b, &mut i);
            }
            1 => i += 8,
            5 => i += 4,
            2 => {
                let len = varint(&b, &mut i) as usize;
                let msg = &b[i..i + len];
                if field == 1 {
                    let (mut piece, mut score, mut j) = (String::new(), 0f32, 0);
                    while j < msg.len() {
                        let k = varint(msg, &mut j);
                        match (k >> 3, k & 7) {
                            (1, 2) => {
                                let l = varint(msg, &mut j) as usize;
                                piece = String::from_utf8_lossy(&msg[j..j + l]).into();
                                j += l;
                            }
                            (2, 5) => {
                                score = f32::from_le_bytes(msg[j..j + 4].try_into().unwrap());
                                j += 4;
                            }
                            (_, 0) => {
                                varint(msg, &mut j);
                            }
                            (_, 2) => {
                                let l = varint(msg, &mut j) as usize;
                                j += l;
                            }
                            (_, 5) => j += 4,
                            (_, 1) => j += 8,
                            _ => break,
                        }
                    }
                    out.insert(piece, score);
                }
                i += len;
            }
            _ => break,
        }
    }
    Ok(out)
}

fn bpe_encode(pieces: &HashMap<String, f32>, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let w: Vec<char> = std::iter::once('\u{2581}').chain(word.to_uppercase().chars()).collect();
        let n = w.len();
        let mut best: Vec<(f32, usize)> = vec![(f32::NEG_INFINITY, 0); n + 1];
        best[0].0 = 0.0;
        for end in 1..=n {
            for start in 0..end {
                let piece: String = w[start..end].iter().collect();
                let score = pieces.get(&piece).copied().or(if end - start == 1 {
                    Some(-100.0)
                } else {
                    None
                });
                if let Some(sc) = score {
                    let cand = best[start].0 + sc;
                    if cand > best[end].0 {
                        best[end] = (cand, start);
                    }
                }
            }
        }
        let mut seg = Vec::new();
        let mut end = n;
        while end > 0 {
            let start = best[end].1;
            seg.push(w[start..end].iter().collect::<String>());
            end = start;
        }
        seg.reverse();
        out.extend(seg);
    }
    out
}

pub struct WakeHit {
    /// Estimated keyword start (16 kHz samples, listener's own counter).
    pub keyword_start_sample: usize,
    /// Where the call's audio starts: the onset of the utterance that begins
    /// with the name. The name itself is stripped from the first transcript.
    pub call_from_sample: usize,
}

pub struct WakeListener {
    spotter: sherpa_onnx::KeywordSpotter,
    stream: sherpa_onnx::OnlineStream,
    pub total: usize,
    vad: sherpa_onnx::VoiceActivityDetector,
    /// (chunk end sample, VAD says speech) history for the initial rule.
    speech_flags: VecDeque<(usize, bool)>,
    /// Recent audio, so the call can start right after the keyword.
    pub ring: VecDeque<f32>,
    pub ring_start: usize,
    pub keywords: String,
    pub min_pause_ms: usize,
}

impl WakeListener {
    pub fn new(
        kws_dir: &Path,
        silero: &Path,
        name: &str,
        threshold: f32,
        score: f32,
        min_pause_ms: usize,
    ) -> anyhow::Result<Self> {
        let pieces = load_pieces(&kws_dir.join("bpe.model"))?;
        let keywords = format!(
            "{} @{}",
            bpe_encode(&pieces, name).join(" "),
            name.replace(' ', "_")
        );
        let m = |f: &str| Some(kws_dir.join(f).to_string_lossy().into_owned());
        let mut c = sherpa_onnx::KeywordSpotterConfig::default();
        c.model_config.transducer.encoder = m("encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx");
        c.model_config.transducer.decoder = m("decoder-epoch-12-avg-2-chunk-16-left-64.onnx");
        c.model_config.transducer.joiner = m("joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx");
        c.model_config.tokens = m("tokens.txt");
        c.model_config.num_threads = 1;
        c.keywords_buf = Some(keywords.clone());
        c.keywords_threshold = threshold;
        c.keywords_score = score;
        let spotter = sherpa_onnx::KeywordSpotter::create(&c)
            .ok_or_else(|| anyhow::anyhow!("failed to create keyword spotter"))?;
        let stream = spotter.create_stream();
        let vad = crate::backends::silero_detector(silero, 0.5, 0.2, 0.1, 20.0)?;
        Ok(Self {
            spotter,
            stream,
            total: 0,
            vad,
            speech_flags: VecDeque::new(),
            ring: VecDeque::new(),
            ring_start: 0,
            keywords,
            min_pause_ms,
        })
    }

    /// Feed 16 kHz audio; returns a hit that satisfied the utterance-initial
    /// rule. Rejected hits (name said mid-sentence) are reported on stderr.
    pub fn push(&mut self, samples: &[f32]) -> Option<WakeHit> {
        self.ring.extend(samples.iter().copied());
        let max = 12 * SAMPLE_RATE as usize;
        while self.ring.len() > max {
            self.ring.pop_front();
            self.ring_start += 1;
        }
        self.total += samples.len();
        self.vad.accept_waveform(samples);
        while self.vad.front().is_some() {
            self.vad.pop();
        }
        self.speech_flags.push_back((self.total, self.vad.detected()));
        while self.speech_flags.len() > 100 {
            self.speech_flags.pop_front();
        }

        self.stream.accept_waveform(SAMPLE_RATE as i32, samples);
        let mut hit = None;
        while self.spotter.is_ready(&self.stream) {
            self.spotter.decode(&self.stream);
            if let Some(r) = self.spotter.get_result(&self.stream) {
                if r.keyword.is_empty() {
                    continue;
                }
                // KWS timestamps lose their origin once the spotter resets
                // internally, so only their span (the keyword's length) is
                // used; the keyword ends ~0.25 s before detection.
                let sr = SAMPLE_RATE as f32;
                let span = match (r.timestamps.first(), r.timestamps.last()) {
                    (Some(a), Some(b)) => (b - a).max(0.0) + 0.15,
                    _ => 0.4,
                };
                let end = self.total.saturating_sub((0.25 * sr) as usize);
                let start = end.saturating_sub((span * sr) as usize);
                self.stream = self.spotter.create_stream();
                if std::env::var_os("VOICE_CALL_DEBUG").is_some() {
                    let flags: String = self
                        .speech_flags
                        .iter()
                        .rev()
                        .take(40)
                        .rev()
                        .map(|(e, f)| {
                            format!("{:.1}{} ", *e as f32 / sr, if *f { "S" } else { "_" })
                        })
                        .collect();
                    eprintln!(
                        "kws hit {:?} ts={:?} est start={:.2}s now={:.2}s flags: {flags}",
                        r.keyword,
                        r.timestamps,
                        start as f32 / sr,
                        self.total as f32 / sr
                    );
                }
                if self.utterance_initial(start) {
                    hit = Some(WakeHit {
                        keyword_start_sample: start,
                        call_from_sample: self.utterance_onset(start),
                    });
                    break;
                } else {
                    eprintln!(
                        "\x1b[2m(heard '{}' mid-utterance; ignored)\x1b[0m",
                        r.keyword
                    );
                }
            }
        }
        hit
    }

    /// Utterance-initial rule: no speech in the `min_pause_ms` window before
    /// the keyword (the VAD flag lags by ~0.2 s, so the window ends 0.25 s
    /// before the keyword).
    fn utterance_initial(&self, kw_start: usize) -> bool {
        let sr = SAMPLE_RATE as usize;
        let win_end = kw_start.saturating_sub(sr / 4);
        let win_start = win_end.saturating_sub(self.min_pause_ms * sr / 1000);
        !self
            .speech_flags
            .iter()
            .filter(|(end, _)| *end > win_start && *end <= win_end)
            .any(|(_, speech)| *speech)
    }

    /// Start of the speech run containing `kw_start`, with ~0.2 s pre-roll
    /// (the VAD flag turns on ~0.2 s after speech starts).
    fn utterance_onset(&self, kw_start: usize) -> usize {
        let sr = SAMPLE_RATE as usize;
        let last_quiet = self
            .speech_flags
            .iter()
            .filter(|(end, speech)| !*speech && *end <= kw_start + sr / 4)
            .map(|(end, _)| *end)
            .max()
            .unwrap_or(0);
        last_quiet.saturating_sub(3 * sr / 10).max(kw_start.saturating_sub(sr))
    }

    /// Audio from `from_sample` to now.
    pub fn audio_since(&self, from_sample: usize) -> Vec<f32> {
        let from = from_sample.max(self.ring_start) - self.ring_start;
        self.ring.iter().skip(from).copied().collect()
    }

    pub fn reset(&mut self) {
        // Audio during the call was not fed here; start from a clean slate.
        self.stream = self.spotter.create_stream();
        self.vad.reset();
        self.speech_flags.clear();
        self.ring.clear();
        self.ring_start = self.total;
    }
}
