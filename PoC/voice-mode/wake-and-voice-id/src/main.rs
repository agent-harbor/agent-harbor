// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! wakeid: runs the sherpa-onnx side of the wake-and-voice-id measurements
//! over one or more recording sets and writes raw results as JSON. The
//! numbers (hit rates, EER, tables) are computed by `report.py`.
//!
//! Per file it records:
//! - Silero VAD speech segments (for the "name opens the utterance" rule),
//! - every keyword-spotter hit for each (model, wake name, threshold, boost),
//! - a whisper tiny.en transcript of the first ~1.5 s of every VAD segment
//!   (the optional ASR confirmation looks at the segment holding the hit),
//! - a speaker embedding per speaker-verification model,
//! - the CPU time each of those took (single-threaded inference; files are
//!   processed by several workers in parallel).
//!
//!   wakeid run --models DIR --names harbor,jarvis --out results.json SET_DIR...
//!   wakeid tok --models DIR NAME

mod tok;

use serde::{Deserialize, Serialize};
use sherpa_onnx::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Deserialize, Serialize, Clone, Debug)]
struct Entry {
    file: String,
    #[serde(default)]
    speaker: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    style: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    id: String,
    /// Filled in by wakeid: the set directory and absolute path.
    #[serde(default)]
    set: String,
    #[serde(default)]
    path: String,
    /// "main" (wake word + voice ID) or "impostor" (voice ID only).
    #[serde(default)]
    role: String,
}

#[derive(Serialize)]
struct FileOut {
    #[serde(flatten)]
    entry: Entry,
    dur: f32,
    /// Speech segments [start, end] in seconds.
    segments: Vec<[f32; 2]>,
    vad_ms: f64,
    /// ASR of [segment start - 0.15 s, segment start + window] per segment.
    asr: Vec<AsrOut>,
}

#[derive(Serialize)]
struct AsrOut {
    seg: usize,
    start: f32,
    end: f32,
    text: String,
    ms: f64,
}

#[derive(Serialize, Clone, Debug)]
struct Hit {
    /// Time of the first keyword token (s, from the start of the file).
    t: f32,
    /// Stream time (s) at which the spotter reported the hit.
    det: f32,
}

#[derive(Serialize)]
struct KwsConfigOut {
    threshold: f32,
    score: f32,
    hits: Vec<Vec<Hit>>,
    decode_ms: Vec<f64>,
}

#[derive(Serialize)]
struct KwsOut {
    model: String,
    size_bytes: u64,
    name: String,
    keywords: String,
    configs: Vec<KwsConfigOut>,
    /// Single-threaded (nothing else running) ms per second of audio, measured
    /// on a sample of files with the first config.
    seq_ms_per_s: f64,
}

#[derive(Serialize)]
struct SpkOut {
    model: String,
    size_bytes: u64,
    dim: usize,
    emb: Vec<Vec<f32>>,
    ms: Vec<f64>,
    /// Single-threaded mean ms per utterance and per second of audio (sample).
    seq_ms_per_utt: f64,
    seq_ms_per_s: f64,
}

#[derive(Serialize)]
struct Out {
    sets: Vec<String>,
    files: Vec<FileOut>,
    kws: Vec<KwsOut>,
    spk: Vec<SpkOut>,
    asr_model: String,
    asr_size_bytes: u64,
    asr_window: f32,
    asr_seq_ms_per_clip: f64,
    jobs: usize,
}

enum Tokenizer {
    Unigram(String),
    Lexicon(String),
}

struct KwsModel {
    label: &'static str,
    dir: &'static str,
    encoder: &'static str,
    decoder: &'static str,
    joiner: &'static str,
    tokenizer: Tokenizer,
}

fn kws_models() -> Vec<KwsModel> {
    vec![
        KwsModel {
            label: "gigaspeech-3.3M",
            dir: "sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01",
            encoder: "encoder-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            decoder: "decoder-epoch-12-avg-2-chunk-16-left-64.onnx",
            joiner: "joiner-epoch-12-avg-2-chunk-16-left-64.int8.onnx",
            tokenizer: Tokenizer::Unigram("bpe.model".into()),
        },
        KwsModel {
            label: "zh-en-3M-chunk16",
            dir: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
            encoder: "encoder-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
            decoder: "decoder-epoch-13-avg-2-chunk-16-left-64.onnx",
            joiner: "joiner-epoch-13-avg-2-chunk-16-left-64.int8.onnx",
            tokenizer: Tokenizer::Lexicon("en.phone".into()),
        },
        KwsModel {
            label: "zh-en-3M-chunk8",
            dir: "sherpa-onnx-kws-zipformer-zh-en-3M-2025-12-20",
            encoder: "encoder-epoch-13-avg-2-chunk-8-left-64.int8.onnx",
            decoder: "decoder-epoch-13-avg-2-chunk-8-left-64.onnx",
            joiner: "joiner-epoch-13-avg-2-chunk-8-left-64.int8.onnx",
            tokenizer: Tokenizer::Lexicon("en.phone".into()),
        },
    ]
}

/// The keywords buffer for one name: one line per pronunciation/segmentation.
fn keywords_for(models: &Path, m: &KwsModel, name: &str) -> Result<String, String> {
    let label = name.to_uppercase().replace(' ', "_");
    let lines: Vec<String> = match &m.tokenizer {
        Tokenizer::Unigram(f) => {
            let p = tok::load_sentencepiece(&models.join(m.dir).join(f).to_string_lossy())?;
            vec![tok::unigram_encode(&p, name).join(" ")]
        }
        Tokenizer::Lexicon(f) => {
            let lex = tok::load_lexicon(&models.join(m.dir).join(f).to_string_lossy())?;
            tok::lexicon_encode(&lex, name)?
        }
    };
    Ok(lines.iter().map(|l| format!("{l} @{label}")).collect::<Vec<_>>().join("\n"))
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Runs `f` over 0..n on `jobs` threads, each with its own `init()` state.
fn par_map<S, T: Send>(
    jobs: usize,
    n: usize,
    init: impl Fn() -> S + Sync,
    f: impl Fn(&mut S, usize) -> T + Sync,
) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let mut results: Vec<Option<T>> = (0..n).map(|_| None).collect();
    let chunks: Vec<Vec<(usize, T)>> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..jobs.max(1).min(n.max(1)))
            .map(|_| {
                sc.spawn(|| {
                    let mut st = init();
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        out.push((i, f(&mut st, i)));
                    }
                    out
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().expect("worker panicked")).collect()
    });
    for c in chunks {
        for (i, t) in c {
            results[i] = Some(t);
        }
    }
    results.into_iter().map(|r| r.unwrap()).collect()
}

fn load_sets(dirs: &[(String, &str)]) -> Vec<Entry> {
    let mut out = Vec::new();
    for (d, role) in dirs {
        let dir = PathBuf::from(d);
        let mf = dir.join("manifest.jsonl");
        let text = std::fs::read_to_string(&mf).unwrap_or_else(|e| panic!("{}: {e}", mf.display()));
        for (ln, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let mut e: Entry = serde_json::from_str(line)
                .unwrap_or_else(|err| panic!("{}:{}: {err}", mf.display(), ln + 1));
            e.set = d.clone();
            e.role = role.to_string();
            e.path = dir.join(&e.file).to_string_lossy().into();
            if !Path::new(&e.path).exists() {
                eprintln!("warning: missing {}", e.path);
                continue;
            }
            out.push(e);
        }
    }
    out
}

fn read_wav(p: &str) -> (Vec<f32>, i32) {
    let w = Wave::read(p).unwrap_or_else(|| panic!("cannot read {p}"));
    (w.samples().to_vec(), w.sample_rate())
}

fn vad_config(models: &Path) -> VadModelConfig {
    VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: Some(models.join("silero_vad.onnx").to_string_lossy().into()),
            threshold: 0.5,
            min_silence_duration: 0.25,
            min_speech_duration: 0.1,
            window_size: 512,
            max_speech_duration: 30.0,
        },
        ten_vad: Default::default(),
        sample_rate: 16000,
        num_threads: 1,
        provider: None,
        debug: false,
    }
}

fn vad_segments(vad: &VoiceActivityDetector, s: &[f32]) -> Vec<[f32; 2]> {
    vad.reset();
    let mut segs = Vec::new();
    let mut pop = |vad: &VoiceActivityDetector| {
        while !vad.is_empty() {
            if let Some(seg) = vad.front() {
                let a = seg.start() as f32 / 16000.0;
                segs.push([a, a + seg.n() as f32 / 16000.0]);
            }
            vad.pop();
        }
    };
    for c in s.chunks(512) {
        vad.accept_waveform(c);
        pop(vad);
    }
    vad.flush();
    pop(vad);
    segs
}

fn spot(spotter: &KeywordSpotter, s: &[f32], sr: i32) -> Vec<Hit> {
    let stream = spotter.create_stream();
    let mut hits = Vec::new();
    let mut fed = 0usize;
    let drain = |fed: usize, hits: &mut Vec<Hit>| {
        while spotter.is_ready(&stream) {
            spotter.decode(&stream);
            if let Some(r) = spotter.get_result(&stream) {
                if !r.keyword.is_empty() {
                    let t = r.start_time + r.timestamps.first().copied().unwrap_or(0.0);
                    hits.push(Hit {
                        t,
                        det: fed as f32 / sr as f32,
                    });
                    spotter.reset(&stream);
                }
            }
        }
    };
    let chunk = (sr / 10) as usize;
    for c in s.chunks(chunk) {
        stream.accept_waveform(sr, c);
        fed += c.len();
        drain(fed, &mut hits);
    }
    // Trailing silence so a name at the very end can still be emitted.
    let tail = vec![0.0f32; sr as usize];
    stream.accept_waveform(sr, &tail);
    fed += tail.len();
    stream.input_finished();
    drain(fed, &mut hits);
    hits
}

fn arg_list(v: &str) -> Vec<String> {
    v.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!(
            "usage: wakeid run --models DIR [--names harbor,jarvis] --out FILE SET_DIR...\n       wakeid tok --models DIR NAME"
        );
        std::process::exit(2);
    }
    let cmd = args[0].clone();
    let mut models = PathBuf::from(
        std::env::var("HOME").unwrap() + "/.cache/agent-harbor/voice-poc/wake-and-voice-id/models",
    );
    let mut names = vec!["harbor".to_string()];
    let mut out_path = String::from("results.json");
    let mut thresholds: Vec<f32> = vec![0.05, 0.10, 0.15, 0.20, 0.25, 0.30, 0.40];
    let mut scores: Vec<f32> = vec![1.0, 2.0];
    let mut jobs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .saturating_sub(2)
        .max(1);
    let mut do_asr = true;
    let mut do_spk = true;
    let mut only_kws: Option<Vec<String>> = None;
    let mut asr_window = 1.5f32;
    let mut sets = Vec::new();
    let mut impostor_sets = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let mut val = || {
            i += 1;
            args.get(i).cloned().unwrap_or_else(|| panic!("{a} needs a value"))
        };
        match a {
            "--models" => models = PathBuf::from(val()),
            "--names" => names = arg_list(&val()),
            "--out" => out_path = val(),
            "--thresholds" => {
                thresholds = arg_list(&val()).iter().map(|x| x.parse().unwrap()).collect()
            }
            "--scores" => scores = arg_list(&val()).iter().map(|x| x.parse().unwrap()).collect(),
            "--jobs" => jobs = val().parse().unwrap(),
            "--kws-models" => only_kws = Some(arg_list(&val())),
            "--asr-window" => asr_window = val().parse().unwrap(),
            "--no-asr" => do_asr = false,
            "--no-spk" => do_spk = false,
            "--impostors" => impostor_sets.push(val()),
            _ => sets.push(args[i].clone()),
        }
        i += 1;
    }

    if cmd == "tok" {
        for m in kws_models() {
            for n in &sets {
                match keywords_for(&models, &m, n) {
                    Ok(k) => println!("{:<18} {}", m.label, k.replace('\n', " | ")),
                    Err(e) => println!("{:<18} error: {e}", m.label),
                }
            }
        }
        return;
    }
    assert_eq!(cmd, "run", "unknown command {cmd}");

    let mut all_sets: Vec<(String, &str)> = sets.iter().map(|s| (s.clone(), "main")).collect();
    all_sets.extend(impostor_sets.iter().map(|s| (s.clone(), "impostor")));
    let entries = load_sets(&all_sets);
    eprintln!(
        "{} files from {} set(s), {} workers",
        entries.len(),
        all_sets.len(),
        jobs
    );
    let audio: Vec<(Vec<f32>, i32)> = entries.iter().map(|e| read_wav(&e.path)).collect();
    for (e, (_, sr)) in entries.iter().zip(&audio) {
        assert_eq!(*sr, 16000, "{}: expected 16 kHz", e.path);
    }

    // Timing sample: up to 30 main-set short utterances, run on one thread
    // with nothing else going on (the parallel passes overstate per-file cost).
    let timing: Vec<usize> = (0..entries.len())
        .filter(|&k| entries[k].role == "main" && entries[k].kind != "enroll")
        .step_by(((entries.len() / 30).max(1)) as usize)
        .take(30)
        .collect();
    let timing_audio: f64 = timing.iter().map(|&k| audio[k].0.len() as f64 / 16000.0).sum();

    // --- VAD + ASR -----------------------------------------------------------
    let t0 = Instant::now();
    let vcfg = vad_config(&models);
    let whisper_dir = models.join("sherpa-onnx-whisper-tiny.en");
    let asr_cfg = {
        let mut c = OfflineRecognizerConfig::default();
        c.model_config.whisper.encoder =
            Some(whisper_dir.join("tiny.en-encoder.int8.onnx").to_string_lossy().into());
        c.model_config.whisper.decoder =
            Some(whisper_dir.join("tiny.en-decoder.int8.onnx").to_string_lossy().into());
        c.model_config.whisper.language = Some("en".into());
        c.model_config.whisper.task = Some("transcribe".into());
        c.model_config.tokens =
            Some(whisper_dir.join("tiny.en-tokens.txt").to_string_lossy().into());
        c.model_config.num_threads = 1;
        c
    };
    let files: Vec<FileOut> = par_map(
        jobs,
        entries.len(),
        || {
            let vad = VoiceActivityDetector::create(&vcfg, 60.0).expect("vad");
            let asr = if do_asr {
                Some(OfflineRecognizer::create(&asr_cfg).expect("whisper"))
            } else {
                None
            };
            (vad, asr)
        },
        |(vad, asr), k| {
            let (s, sr) = &audio[k];
            let tv = Instant::now();
            let segments = vad_segments(vad, s);
            let vad_ms = tv.elapsed().as_secs_f64() * 1e3;
            let dur = s.len() as f32 / *sr as f32;
            let mut asr_out = Vec::new();
            if let (Some(asr), true) = (asr, entries[k].role == "main") {
                for (si, seg) in segments.iter().enumerate() {
                    let a = (seg[0] - 0.15).max(0.0);
                    let b = (seg[0] + asr_window).min(dur);
                    let clip = &s[(a * 16000.0) as usize..(b * 16000.0) as usize];
                    let ta = Instant::now();
                    let st = asr.create_stream();
                    st.accept_waveform(*sr, clip);
                    asr.decode(&st);
                    let text = st.get_result().map(|r| r.text).unwrap_or_default();
                    asr_out.push(AsrOut {
                        seg: si,
                        start: a,
                        end: b,
                        text: text.trim().into(),
                        ms: ta.elapsed().as_secs_f64() * 1e3,
                    });
                }
            }
            FileOut {
                entry: entries[k].clone(),
                dur,
                segments,
                vad_ms,
                asr: asr_out,
            }
        },
    );
    eprintln!("vad+asr: {:.1}s", t0.elapsed().as_secs_f64());
    let mut asr_seq_ms_per_clip = 0.0;
    if do_asr && !timing.is_empty() {
        let asr = OfflineRecognizer::create(&asr_cfg).expect("whisper");
        let t = Instant::now();
        for &k in &timing {
            let clip = &audio[k].0[..audio[k].0.len().min((asr_window * 16000.0) as usize)];
            let st = asr.create_stream();
            st.accept_waveform(16000, clip);
            asr.decode(&st);
        }
        asr_seq_ms_per_clip = t.elapsed().as_secs_f64() * 1e3 / timing.len() as f64;
    }

    // --- KWS -----------------------------------------------------------------
    let mut kws = Vec::new();
    for m in kws_models() {
        if let Some(only) = &only_kws {
            if !only.iter().any(|o| o == m.label) {
                continue;
            }
        }
        let dir = models.join(m.dir);
        if !dir.join(m.encoder).exists() {
            eprintln!("skipping {} (not downloaded)", m.label);
            continue;
        }
        let size = file_size(&dir.join(m.encoder))
            + file_size(&dir.join(m.decoder))
            + file_size(&dir.join(m.joiner));
        for name in &names {
            let keywords = match keywords_for(&models, &m, name) {
                Ok(k) => k,
                Err(e) => {
                    eprintln!("{} / {name}: {e}", m.label);
                    continue;
                }
            };
            let t0 = Instant::now();
            let mut configs = Vec::new();
            for &score in &scores {
                for &threshold in &thresholds {
                    let mut c = KeywordSpotterConfig::default();
                    c.model_config.transducer.encoder =
                        Some(dir.join(m.encoder).to_string_lossy().into());
                    c.model_config.transducer.decoder =
                        Some(dir.join(m.decoder).to_string_lossy().into());
                    c.model_config.transducer.joiner =
                        Some(dir.join(m.joiner).to_string_lossy().into());
                    c.model_config.tokens = Some(dir.join("tokens.txt").to_string_lossy().into());
                    c.model_config.num_threads = 1;
                    c.keywords_buf = Some(keywords.clone());
                    c.keywords_threshold = threshold;
                    c.keywords_score = score;
                    let spotter = KeywordSpotter::create(&c).expect("spotter");
                    let res: Vec<(Vec<Hit>, f64)> = par_map(
                        jobs,
                        entries.len(),
                        || (),
                        |_, k| {
                            if entries[k].role != "main" {
                                return (Vec::new(), 0.0);
                            }
                            let (s, sr) = &audio[k];
                            let t = Instant::now();
                            let h = spot(&spotter, s, *sr);
                            (h, t.elapsed().as_secs_f64() * 1e3)
                        },
                    );
                    let (hits, decode_ms) = res.into_iter().unzip();
                    configs.push(KwsConfigOut {
                        threshold,
                        score,
                        hits,
                        decode_ms,
                    });
                }
            }
            eprintln!(
                "kws {} / {name}: {} configs in {:.1}s",
                m.label,
                configs.len(),
                t0.elapsed().as_secs_f64()
            );
            let seq_ms_per_s = {
                let mut c = KeywordSpotterConfig::default();
                c.model_config.transducer.encoder =
                    Some(dir.join(m.encoder).to_string_lossy().into());
                c.model_config.transducer.decoder =
                    Some(dir.join(m.decoder).to_string_lossy().into());
                c.model_config.transducer.joiner =
                    Some(dir.join(m.joiner).to_string_lossy().into());
                c.model_config.tokens = Some(dir.join("tokens.txt").to_string_lossy().into());
                c.model_config.num_threads = 1;
                c.keywords_buf = Some(keywords.clone());
                let spotter = KeywordSpotter::create(&c).expect("spotter");
                let t = Instant::now();
                for &k in &timing {
                    spot(&spotter, &audio[k].0, 16000);
                }
                // spot() appends 1 s of silence per file.
                t.elapsed().as_secs_f64() * 1e3 / (timing_audio + timing.len() as f64)
            };
            kws.push(KwsOut {
                model: m.label.into(),
                size_bytes: size,
                name: name.clone(),
                keywords: keywords.clone(),
                configs,
                seq_ms_per_s,
            });
        }
    }

    // --- Speaker embeddings ----------------------------------------------------
    let mut spk = Vec::new();
    if do_spk {
        let mut spk_models: Vec<PathBuf> = std::fs::read_dir(models.join("speaker"))
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "onnx"))
                    .collect()
            })
            .unwrap_or_default();
        spk_models.sort();
        for mp in spk_models {
            let t0 = Instant::now();
            let cfg = SpeakerEmbeddingExtractorConfig {
                model: Some(mp.to_string_lossy().into()),
                num_threads: 1,
                debug: false,
                provider: None,
            };
            let ex = match SpeakerEmbeddingExtractor::create(&cfg) {
                Some(x) => x,
                None => {
                    eprintln!("cannot load {}", mp.display());
                    continue;
                }
            };
            let dim = ex.dim() as usize;
            let res: Vec<(Vec<f32>, f64)> = par_map(
                jobs,
                entries.len(),
                || (),
                |_, k| {
                    let (s, sr) = &audio[k];
                    let t = Instant::now();
                    let st = ex.create_stream().unwrap();
                    st.accept_waveform(*sr, s);
                    st.input_finished();
                    let e = ex.compute(&st).unwrap_or_else(|| vec![0.0; dim]);
                    (e, t.elapsed().as_secs_f64() * 1e3)
                },
            );
            let (emb, ms) = res.into_iter().unzip();
            let label = mp.file_stem().unwrap().to_string_lossy().to_string();
            eprintln!("spk {label}: {:.1}s", t0.elapsed().as_secs_f64());
            let t = Instant::now();
            for &k in &timing {
                let st = ex.create_stream().unwrap();
                st.accept_waveform(16000, &audio[k].0);
                st.input_finished();
                ex.compute(&st);
            }
            let total = t.elapsed().as_secs_f64() * 1e3;
            let (seq_ms_per_utt, seq_ms_per_s) = (
                total / timing.len().max(1) as f64,
                total / timing_audio.max(1e-9),
            );
            spk.push(SpkOut {
                model: label,
                size_bytes: file_size(&mp),
                dim,
                emb,
                ms,
                seq_ms_per_utt,
                seq_ms_per_s,
            });
        }
    }

    let asr_files = ["tiny.en-encoder.int8.onnx", "tiny.en-decoder.int8.onnx"];
    let mut sets = sets;
    sets.extend(impostor_sets);
    let out = Out {
        sets,
        files,
        kws,
        spk,
        asr_model: "whisper tiny.en (int8, sherpa-onnx)".into(),
        asr_size_bytes: asr_files.iter().map(|f| file_size(&whisper_dir.join(f))).sum(),
        asr_window,
        asr_seq_ms_per_clip,
        jobs,
    };
    std::fs::write(&out_path, serde_json::to_string(&out).unwrap()).unwrap();
    eprintln!("wrote {out_path}");
}
