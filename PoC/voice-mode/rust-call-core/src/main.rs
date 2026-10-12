// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! voice-call: a local voice conversation on `ah_voice::VoiceCallSession`.
//!
//! Mic (cpal) -> 100 ms WAV chunks -> VoiceCallSession (VAD -> Whisper ->
//! brain responder -> TTS) -> AssistantAudio -> speakers (cpal), with
//! barge-in, an optional wake word, and a file mode for measurements.

mod audio;
mod backends;
mod brain;
mod wake;

use ah_voice::backend::{TtsOptions, VadOptions};
use ah_voice::pipeline::BackendVoicePipeline;
use ah_voice::{
    AudioRecorder, ThresholdVadBackend, VadBackend, VoiceCallAudioChunk, VoiceCallEndPolicy,
    VoiceCallEndReason, VoiceCallEvent, VoiceCallOptions, VoiceCallSession, VoiceCallSource,
};
use audio::{Player, rms};
use backends::{SAMPLE_RATE, Timings, TurnTiming};
use brain::{BrainApi, BrainResponder};
use clap::{Parser, Subcommand};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const CHUNK: usize = 1600; // 100 ms at 16 kHz

#[derive(Parser, Debug, Clone)]
#[command(about = "Local voice call on Agent Harbor's ah_voice::VoiceCallSession")]
struct Args {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Brain base URL (OpenAI/Anthropic-compatible, see PoC/voice-mode/brain).
    #[arg(long, default_value = "http://127.0.0.1:8787/v1")]
    brain_url: String,
    /// chat-stream (OpenAI SSE; measures first token) or messages (Anthropic, non-streaming).
    #[arg(long, default_value = "chat-stream")]
    brain_api: String,
    /// Wake mode: wait for "<name> ..." before opening a call.
    #[arg(long)]
    wake: Option<String>,
    #[arg(long, default_value_t = 0.25)]
    kws_threshold: f32,
    #[arg(long, default_value_t = 1.0)]
    kws_score: f32,
    /// Silence required before the wake name (utterance-initial rule).
    #[arg(long, default_value_t = 400)]
    wake_pause_ms: usize,
    /// End the call after this long without speech (wake mode; 0 = never).
    #[arg(long, default_value_t = 30)]
    idle_timeout_s: u64,
    /// kokoro (engine cached), kokoro-core (ah_voice backend as-is), say, say-core.
    #[arg(long, default_value = "kokoro")]
    tts: String,
    #[arg(long, default_value = "af_heart")]
    voice: String,
    /// Kokoro weights: fp32 (faster on M1 CPU) or int8 (smaller).
    #[arg(long, default_value = "fp32")]
    kokoro: String,
    /// Whisper model: tiny, base, small.
    #[arg(long, default_value = "base")]
    whisper_model: String,
    /// silero (PoC VadBackend over sherpa-onnx) or threshold (ah_voice built-in).
    #[arg(long, default_value = "silero")]
    vad: String,
    /// Silero speech probability, or amplitude for --vad threshold.
    #[arg(long)]
    vad_threshold: Option<f32>,
    /// Trailing silence that ends a user turn.
    #[arg(long, default_value_t = 600)]
    silence_ms: u64,
    /// You wear headphones: no echo gating, barge-in on any speech.
    #[arg(long)]
    headphones: bool,
    /// Without headphones: mic must exceed this multiple of the predicted echo to barge in.
    #[arg(long, default_value_t = 3.0)]
    barge_ratio: f32,
    /// File test mode input (16 kHz mono preferred).
    #[arg(long)]
    input_wav: Option<PathBuf>,
    /// File test mode output: input plus replies on a wall-clock timeline.
    #[arg(long)]
    output_wav: Option<PathBuf>,
    #[arg(long, env = "VOICE_CALL_HOME")]
    home: Option<PathBuf>,
}

#[derive(Subcommand, Debug, Clone)]
enum Cmd {
    /// Run a fake brain for repeatable tests.
    FakeBrain {
        #[arg(long, default_value_t = 8788)]
        port: u16,
        #[arg(long, default_value_t = 300)]
        first_token_ms: u64,
        #[arg(long, default_value_t = 600)]
        total_ms: u64,
    },
    /// Time TTS synthesis for one sentence with the selected --tts/--voice.
    TtsBench {
        #[arg(
            long,
            default_value = "Sure. Seven times eight is fifty-six. Anything else you want me to work out?"
        )]
        text: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn home(args: &Args) -> PathBuf {
    args.home
        .clone()
        .unwrap_or_else(|| dirs_home().join(".cache/agent-harbor/voice-poc/rust-call-core"))
}

fn dirs_home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

pub fn peak_rss_mib() -> f64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    // macOS reports bytes.
    usage.ru_maxrss as f64 / (1024.0 * 1024.0)
}

/// Everything needed to open calls repeatedly.
struct CallFactory {
    asr: Arc<dyn ah_voice::AsrBackend>,
    tts: Arc<dyn ah_voice::TtsBackend>,
    silero: PathBuf,
    args: Args,
    client: reqwest::Client,
    calls: u64,
}

enum SessionMsg {
    Chunk(Vec<f32>),
    Finish,
    Terminate(VoiceCallEndReason),
}

enum SessionOut {
    Event(VoiceCallEvent),
    Error(String),
    Closed,
}

struct OpenCall {
    tx: UnboundedSender<SessionMsg>,
    rx: UnboundedReceiver<SessionOut>,
    timings: Timings,
    /// (end sample, instant that sample was captured) for chunks sent.
    clock: VecDeque<(usize, Instant)>,
    samples_sent: usize,
    turns_done: u64,
    turn_reports: Vec<String>,
}

impl OpenCall {
    fn send(&mut self, samples: Vec<f32>, captured_at: Instant) {
        if samples.is_empty() {
            return;
        }
        self.samples_sent += samples.len();
        self.clock.push_back((self.samples_sent, captured_at));
        while self.clock.len() > 3000 {
            self.clock.pop_front();
        }
        let _ = self.tx.send(SessionMsg::Chunk(samples));
    }

    fn instant_of_sample(&self, sample: usize) -> Option<Instant> {
        let (end, at) = self.clock.iter().find(|(end, _)| *end >= sample)?;
        let back = (*end - sample) as f64 / SAMPLE_RATE as f64;
        at.checked_sub(Duration::from_secs_f64(back))
    }

    fn busy(&self) -> bool {
        self.timings.lock().unwrap().len() as u64 > self.turns_done
    }
}

impl CallFactory {
    fn open(&mut self, strip_name: Option<String>, captions: bool) -> OpenCall {
        self.calls += 1;
        let timings: Timings = Arc::new(Mutex::new(Vec::new()));
        let pipeline = BackendVoicePipeline::new(
            "voice-call-poc",
            Arc::new(backends::TimedAsr {
                inner: self.asr.clone(),
                timings: timings.clone(),
                captions,
            }),
            Some(Arc::new(backends::TimedTts {
                inner: self.tts.clone(),
                timings: timings.clone(),
            })),
            None,
        );
        let vad_backend: Arc<dyn VadBackend> = if self.args.vad == "threshold" {
            Arc::new(backends::RecordingVad {
                inner: Arc::new(ThresholdVadBackend::default()),
                timings: timings.clone(),
            })
        } else {
            Arc::new(backends::SileroVadBackend {
                model: self.silero.clone(),
                threshold: self.args.vad_threshold.unwrap_or(0.5),
                timings: timings.clone(),
            })
        };
        let responder = BrainResponder {
            client: self.client.clone(),
            base_url: self.args.brain_url.clone(),
            api: if self.args.brain_api == "messages" {
                BrainApi::Messages
            } else {
                BrainApi::ChatStream
            },
            timings: timings.clone(),
            captions,
            strip_leading: strip_name,
            goodbye: "Okay, talk to you later. Bye!".into(),
        };
        let mut end_policy = VoiceCallEndPolicy::default();
        end_policy.user_end_phrases.push("bye bye".into());
        let session = VoiceCallSession::new(
            format!("poc-call-{}", self.calls),
            pipeline,
            vad_backend,
            responder,
            VoiceCallOptions {
                source: VoiceCallSource::AlwaysOn,
                vad: VadOptions {
                    threshold: self.args.vad_threshold.unwrap_or(0.02),
                    min_speech_ms: 250,
                    pre_roll_ms: 300,
                    post_roll_ms: 150,
                    silence_timeout_ms: self.args.silence_ms,
                    max_segment_ms: 30_000,
                },
                tts: TtsOptions {
                    voice: self.args.tts.starts_with("kokoro").then(|| self.args.voice.clone()),
                    sample_rate_hz: None,
                },
                end_policy,
                ..VoiceCallOptions::default()
            },
        );
        let (tx, mut in_rx) = unbounded_channel::<SessionMsg>();
        let (out_tx, rx) = unbounded_channel::<SessionOut>();
        tokio::spawn(async move {
            let mut session = session;
            while let Some(msg) = in_rx.recv().await {
                let result = match msg {
                    SessionMsg::Chunk(samples) => {
                        match AudioRecorder::encode_wav(&samples, SAMPLE_RATE) {
                            Ok(wav) => session.push_chunk(VoiceCallAudioChunk::wav(wav)).await,
                            Err(e) => Err(e),
                        }
                    }
                    SessionMsg::Finish => session.finish(VoiceCallEndReason::ClientClosed).await,
                    SessionMsg::Terminate(reason) => Ok(session.terminate(reason)),
                };
                match result {
                    Ok(events) => events.into_iter().for_each(|e| {
                        let _ = out_tx.send(SessionOut::Event(e));
                    }),
                    Err(e) => {
                        let _ = out_tx.send(SessionOut::Error(e.to_string()));
                    }
                }
                if session.is_closed() {
                    break;
                }
            }
            let _ = out_tx.send(SessionOut::Closed);
        });
        OpenCall {
            tx,
            rx,
            timings,
            clock: VecDeque::new(),
            samples_sent: 0,
            turns_done: 0,
            turn_reports: Vec::new(),
        }
    }
}

fn ms(a: Instant, b: Option<Instant>) -> String {
    match b {
        Some(b) if b >= a => format!("{:>5}", b.duration_since(a).as_millis()),
        Some(_) => "   <0".into(),
        None => "    -".into(),
    }
}

fn report_turn(
    turn: u64,
    t: &TurnTiming,
    eos: Option<Instant>,
    audio_at: Option<Instant>,
    audio_label: &str,
) -> String {
    let Some(eos) = eos.or(t.segment_closed_at) else {
        return format!("turn {turn}: no timing");
    };
    format!(
        "turn {turn}: speech {:>4} ms | end of speech -> vad close {} | transcript {} | brain 1st token {} | reply text {} | tts done {} | {audio_label} {} ms (reply audio {} ms{})",
        t.speech_ms,
        ms(eos, t.segment_closed_at),
        ms(eos, t.asr_done_at),
        ms(
            eos,
            if t.brain_called {
                t.brain_first_token_at
            } else {
                None
            }
        ),
        ms(eos, t.brain_done_at),
        ms(eos, t.tts_done_at),
        ms(eos, audio_at),
        t.tts_audio_ms,
        if t.brain_called {
            ""
        } else {
            ", brain not called"
        }
    )
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Some(Cmd::FakeBrain {
        port,
        first_token_ms,
        total_ms,
    }) = args.cmd
    {
        return brain::run_fake_brain(port, first_token_ms, total_ms).await;
    }
    let home = home(&args);
    let models = home.join("models");
    let t0 = Instant::now();
    let choice = backends::build_asr_tts(
        &models,
        &home.join("whisper"),
        &args.whisper_model,
        &args.tts,
        &args.voice,
        &args.kokoro,
    )?;
    let load_ms = t0.elapsed().as_millis();
    if let Some(Cmd::TtsBench { text, out }) = &args.cmd {
        eprintln!("TTS : {} (created in {load_ms} ms)", choice.tts_label);
        for i in 0..3 {
            let t = Instant::now();
            let audio = choice.tts.synthesize(text, TtsOptions::default()).await?;
            let took = t.elapsed().as_millis();
            eprintln!(
                "run {i}: {took} ms for {} ms of audio (RTF {:.2})",
                audio.duration_ms,
                took as f64 / audio.duration_ms.max(1) as f64
            );
            if let Some(out) = out {
                std::fs::write(out, &audio.data)?;
            }
        }
        eprintln!("peak RSS {:.0} MiB", peak_rss_mib());
        return Ok(());
    }
    eprintln!("ASR : {}", choice.asr_label);
    eprintln!("TTS : {}", choice.tts_label);
    eprintln!(
        "VAD : {}",
        if args.vad == "threshold" {
            "ah_voice ThresholdVadBackend (amplitude)"
        } else {
            "Silero via sherpa-onnx (PoC VadBackend)"
        }
    );
    eprintln!("brain: {} ({})", args.brain_url, args.brain_api);

    // Warm-up: first whisper call compiles Metal kernels, first Kokoro call
    // allocates; both would otherwise land on the first real turn.
    let t1 = Instant::now();
    let silence = AudioRecorder::encode_wav(&vec![0.0f32; SAMPLE_RATE as usize], SAMPLE_RATE)?;
    let _ = choice
        .asr
        .transcribe(ah_voice::AudioInput::wav(silence), Default::default())
        .await;
    let asr_warm = t1.elapsed().as_millis();
    let t2 = Instant::now();
    let _ = choice.tts.synthesize("Ready.", TtsOptions::default()).await;
    let tts_warm = t2.elapsed().as_millis();
    eprintln!(
        "startup: backends {load_ms} ms (whisper {} ms, tts {} ms), ASR warm-up {asr_warm} ms, TTS warm-up {tts_warm} ms, RSS peak {:.0} MiB",
        choice.asr_load_ms,
        choice.tts_load_ms,
        peak_rss_mib()
    );

    let factory = CallFactory {
        asr: choice.asr,
        tts: choice.tts,
        silero: models.join("silero_vad.onnx"),
        args: args.clone(),
        client: reqwest::Client::builder().no_proxy().build()?,
        calls: 0,
    };
    if let Some(input) = &args.input_wav {
        run_file(factory, input, args.output_wav.as_deref()).await
    } else {
        run_live(factory, &models).await
    }
}

// ------------------------------------------------------------- file mode ---

async fn run_file(
    mut factory: CallFactory,
    input: &Path,
    output: Option<&Path>,
) -> anyhow::Result<()> {
    let mut reader = hound::WavReader::open(input)?;
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.unwrap_or(0) as f32 / scale).collect()
        }
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.unwrap_or(0.0)).collect(),
    };
    let ch = spec.channels as usize;
    let mono: Vec<f32> = raw.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect();
    let mut input_16k = audio::resample_linear(&mono, spec.sample_rate, SAMPLE_RATE);
    let speech_len = input_16k.len();
    // Trailing silence so the last turn ends by VAD hangover, as it would live.
    input_16k.extend(std::iter::repeat_n(0.0, SAMPLE_RATE as usize * 2));
    eprintln!(
        "file mode: {} ({:.1} s), fed in real time",
        input.display(),
        speech_len as f32 / SAMPLE_RATE as f32
    );

    let start = Instant::now();
    let mut fed = 0usize;
    let mut call_offset = 0usize;
    let mut call = if let Some(name) = factory.args.wake.clone() {
        // Wake path: keyword spotting first, then the call gets the rest of
        // the utterance, exactly as in live mode.
        let models = home(&factory.args).join("models");
        let kws = models.join("sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01");
        let a = &factory.args;
        let mut w = wake::WakeListener::new(
            &kws,
            &models.join("silero_vad.onnx"),
            &name,
            a.kws_threshold,
            a.kws_score,
            a.wake_pause_ms,
        )?;
        eprintln!("wake: listening for \"{name}\" (keywords: {})", w.keywords);
        let hit = loop {
            if fed >= input_16k.len() {
                anyhow::bail!("wake word \"{name}\" not heard in {}", input.display());
            }
            let due = start + Duration::from_secs_f64((fed + CHUNK) as f64 / SAMPLE_RATE as f64);
            tokio::time::sleep_until(due.into()).await;
            let end = (fed + CHUNK).min(input_16k.len());
            let hit = w.push(&input_16k[fed..end]);
            fed = end;
            if let Some(hit) = hit {
                break hit;
            }
        };
        println!(
            "\x1b[1;33m[wake] heard \"{name}\" at ~{:.2} s, detected at {:.2} s — call open from {:.2} s\x1b[0m",
            hit.keyword_start_sample as f32 / SAMPLE_RATE as f32,
            fed as f32 / SAMPLE_RATE as f32,
            hit.call_from_sample as f32 / SAMPLE_RATE as f32,
        );
        let mut call = factory.open(Some(name), true);
        call_offset = hit.call_from_sample;
        let rest = input_16k[hit.call_from_sample..fed].to_vec();
        for c in rest.chunks(CHUNK) {
            call.send(c.to_vec(), Instant::now());
        }
        call
    } else {
        factory.open(None, true)
    };
    let mut replies: Vec<(u64, Instant, Vec<f32>, u32)> = Vec::new();
    let mut finished = false;
    let mut closed = false;
    while !closed {
        // Feed the next chunk when its real-time slot arrives.
        let next_due = start + Duration::from_secs_f64((fed + CHUNK) as f64 / SAMPLE_RATE as f64);
        tokio::select! {
            _ = tokio::time::sleep_until(next_due.into()), if fed < input_16k.len() => {
                let end = (fed + CHUNK).min(input_16k.len());
                call.send(input_16k[fed..end].to_vec(), next_due);
                fed = end;
            }
            _ = std::future::ready(()), if fed >= input_16k.len() && !finished => {
                let _ = call.tx.send(SessionMsg::Finish);
                finished = true;
            }
            out = call.rx.recv() => match out {
                Some(SessionOut::Event(VoiceCallEvent::AssistantAudio(ev))) => {
                    let now = Instant::now();
                    let (samples, sr) = AudioRecorder::decode_wav(&ev.audio.data)?;
                    let t = call.timings.lock().unwrap().get(ev.turn_index as usize - 1).cloned().unwrap_or_default();
                    let eos = Some(start + Duration::from_secs_f64((call_offset + t.speech_end_sample) as f64 / SAMPLE_RATE as f64));
                    let line = report_turn(ev.turn_index, &t, eos, Some(now), "audio ready");
                    println!("\x1b[2m{line}\x1b[0m");
                    call.turn_reports.push(line);
                    call.turns_done = ev.turn_index;
                    if ev.audio.duration_ms > 0 {
                        replies.push((ev.turn_index, now, samples, sr));
                    }
                }
                Some(SessionOut::Event(VoiceCallEvent::Ended(ev))) => {
                    println!("call ended: {:?} after {} turns", ev.reason, ev.completed_turns);
                }
                Some(SessionOut::Event(VoiceCallEvent::UserTurn(_))) => {}
                Some(SessionOut::Error(e)) => {
                    eprintln!("turn error: {e}");
                    call.turns_done = call.timings.lock().unwrap().len() as u64;
                }
                Some(SessionOut::Closed) | None => closed = true,
            }
        }
    }

    if let Some(output) = output {
        let out_rate = replies.first().map(|r| r.3).unwrap_or(24_000);
        let mut timeline = audio::resample_linear(&input_16k[..speech_len], SAMPLE_RATE, out_rate);
        for (_, at, samples, sr) in &replies {
            let offset = (at.duration_since(start).as_secs_f64() * out_rate as f64) as usize;
            let samples = audio::resample_linear(samples, *sr, out_rate);
            if timeline.len() < offset + samples.len() {
                timeline.resize(offset + samples.len(), 0.0);
            }
            for (i, s) in samples.iter().enumerate() {
                timeline[offset + i] += s;
            }
        }
        let mut w = hound::WavWriter::create(
            output,
            hound::WavSpec {
                channels: 1,
                sample_rate: out_rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        for s in timeline {
            w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
        }
        w.finalize()?;
        eprintln!(
            "wrote {} (input + replies placed at the time their audio was ready)",
            output.display()
        );
    }
    eprintln!("peak RSS {:.0} MiB", peak_rss_mib());
    Ok(())
}

// ------------------------------------------------------------- live mode ---

struct LiveCall {
    call: OpenCall,
    /// Last few mic chunks held back while the assistant is speaking; sent
    /// as real audio on barge-in (so the session keeps the speech onset),
    /// otherwise replaced by silence (echo gate).
    holdback: VecDeque<Vec<f32>>,
    barged: bool,
    speech_run: u32,
    ending: bool,
    last_activity: Instant,
    pending_audio: VecDeque<u64>,
}

async fn run_live(mut factory: CallFactory, models: &Path) -> anyhow::Result<()> {
    let args = factory.args.clone();
    let (mic_tx, mut mic_rx) = unbounded_channel();
    let (_out_stream, player, out_name) = Player::start()?;
    let (_mic_stream, mic_name) = audio::start_mic(mic_tx)?;
    eprintln!("mic : {mic_name}\nout : {out_name}");
    if !args.headphones {
        eprintln!(
            "(no echo cancellation: the mic is gated while the assistant speaks; talk clearly louder than it to interrupt, or use --headphones)"
        );
    }

    let mut wake = match &args.wake {
        Some(name) => {
            let kws = models.join("sherpa-onnx-kws-zipformer-gigaspeech-3.3M-2024-01-01");
            let w = wake::WakeListener::new(
                &kws,
                &models.join("silero_vad.onnx"),
                name,
                args.kws_threshold,
                args.kws_score,
                args.wake_pause_ms,
            )?;
            eprintln!(
                "wake: say \"{name}, <request>\" after a short pause (keywords: {})",
                w.keywords
            );
            Some(w)
        }
        None => None,
    };
    let mut barge_vad =
        backends::silero_detector(&models.join("silero_vad.onnx"), 0.5, 0.3, 0.15, 20.0)?;
    let mut echo_gain = 0.6f32;
    let mut pending: Vec<f32> = Vec::new();
    let mut live: Option<LiveCall> = None;
    let mut all_reports: Vec<String> = Vec::new();
    if wake.is_none() {
        live = Some(new_live(&mut factory, None));
        eprintln!("call open — start talking (Ctrl-C to quit; say \"goodbye\" to hang up)");
    }
    let mut tick = tokio::time::interval(Duration::from_millis(50));

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            frame = mic_rx.recv() => {
                let Some((samples, captured_at)) = frame else { break };
                pending.extend(samples);
                while pending.len() >= CHUNK {
                    let chunk: Vec<f32> = pending.drain(..CHUNK).collect();
                    let chunk_at = captured_at - Duration::from_secs_f64(pending.len() as f64 / SAMPLE_RATE as f64);
                    if let Some(lc) = live.as_mut() {
                        handle_call_chunk(lc, chunk, chunk_at, &player, &mut barge_vad, &mut echo_gain, &args);
                    } else if let Some(w) = wake.as_mut() {
                        if player.is_playing() {
                            continue;
                        }
                        if let Some(hit) = w.push(&chunk) {
                            let name = args.wake.clone().unwrap();
                            let mut lc = new_live(&mut factory, Some(name.clone()));
                            let rest = w.audio_since(hit.call_from_sample);
                            let n = rest.len();
                            println!("\x1b[1;33m[wake] heard \"{name}\" ({} ms ago) — call open\x1b[0m",
                                (w.total - hit.keyword_start_sample) * 1000 / SAMPLE_RATE as usize);
                            for (i, c) in rest.chunks(CHUNK).enumerate() {
                                let end = ((i + 1) * CHUNK).min(n);
                                let at = chunk_at - Duration::from_secs_f64((n - end) as f64 / SAMPLE_RATE as f64);
                                lc.call.send(c.to_vec(), at);
                            }
                            live = Some(lc);
                        }
                    }
                }
            }
            out = async { live.as_mut().unwrap().call.rx.recv().await }, if live.is_some() => {
                let lc = live.as_mut().unwrap();
                match out {
                    Some(SessionOut::Event(VoiceCallEvent::UserTurn(_))) => lc.last_activity = Instant::now(),
                    Some(SessionOut::Event(VoiceCallEvent::AssistantAudio(ev))) => {
                        lc.call.turns_done = ev.turn_index;
                        lc.last_activity = Instant::now();
                        if ev.audio.duration_ms > 0 {
                            let (samples, sr) = AudioRecorder::decode_wav(&ev.audio.data)?;
                            player.enqueue(ev.turn_index, &samples, sr);
                            lc.barged = false;
                            lc.speech_run = 0;
                            lc.pending_audio.push_back(ev.turn_index);
                        } else {
                            let t = lc.call.timings.lock().unwrap().get(ev.turn_index as usize - 1).cloned().unwrap_or_default();
                            let eos = lc.call.instant_of_sample(t.speech_end_sample);
                            let line = report_turn(ev.turn_index, &t, eos, None, "no audio");
                            println!("\x1b[2m{line}\x1b[0m");
                        }
                    }
                    Some(SessionOut::Event(VoiceCallEvent::Ended(ev))) => {
                        println!("\x1b[1;33m[call ended: {:?}, {} turns]\x1b[0m", ev.reason, ev.completed_turns);
                        lc.ending = true;
                    }
                    Some(SessionOut::Error(e)) => {
                        eprintln!("turn error: {e}");
                        lc.call.turns_done = lc.call.timings.lock().unwrap().len() as u64;
                    }
                    Some(SessionOut::Closed) | None => lc.ending = true,
                }
            }
            _ = tick.tick() => {
                if let Some(lc) = live.as_mut() {
                    for (turn, at) in player.take_first_played() {
                        if lc.pending_audio.front() == Some(&turn) {
                            lc.pending_audio.pop_front();
                        }
                        let t = lc.call.timings.lock().unwrap().get(turn as usize - 1).cloned().unwrap_or_default();
                        let eos = lc.call.instant_of_sample(t.speech_end_sample);
                        let line = report_turn(turn, &t, eos, Some(at), "first audio played");
                        println!("\x1b[2m{line}\x1b[0m");
                        lc.call.turn_reports.push(line);
                    }
                    if player.is_playing() {
                        lc.last_activity = Instant::now();
                    }
                    let idle = args.wake.is_some() && args.idle_timeout_s > 0
                        && lc.last_activity.elapsed() > Duration::from_secs(args.idle_timeout_s)
                        && !lc.call.busy() && !lc.ending;
                    if idle {
                        let _ = lc.call.tx.send(SessionMsg::Terminate(VoiceCallEndReason::IdleTimeout));
                        lc.ending = true;
                    }
                    if lc.ending && !player.is_playing() && lc.pending_audio.is_empty() {
                        all_reports.append(&mut lc.call.turn_reports);
                        live = None;
                        match wake.as_mut() {
                            Some(w) => {
                                w.reset();
                                println!("\x1b[1;33m[listening for \"{}\"]\x1b[0m", args.wake.as_deref().unwrap_or(""));
                            }
                            None => break,
                        }
                    }
                }
            }
        }
    }
    player.stop();
    if let Some(mut lc) = live {
        all_reports.append(&mut lc.call.turn_reports);
    }
    eprintln!("\n--- {} turns ---", all_reports.len());
    for r in &all_reports {
        eprintln!("{r}");
    }
    eprintln!("peak RSS {:.0} MiB", peak_rss_mib());
    Ok(())
}

fn new_live(factory: &mut CallFactory, strip_name: Option<String>) -> LiveCall {
    LiveCall {
        call: factory.open(strip_name, true),
        holdback: VecDeque::new(),
        barged: false,
        speech_run: 0,
        ending: false,
        last_activity: Instant::now(),
        pending_audio: VecDeque::new(),
    }
}

fn handle_call_chunk(
    lc: &mut LiveCall,
    chunk: Vec<f32>,
    chunk_at: Instant,
    player: &Player,
    barge_vad: &mut sherpa_onnx::VoiceActivityDetector,
    echo_gain: &mut f32,
    args: &Args,
) {
    barge_vad.accept_waveform(&chunk);
    while barge_vad.front().is_some() {
        barge_vad.pop();
    }
    let speech = barge_vad.detected();
    if speech {
        lc.last_activity = Instant::now();
    }
    // The assistant is audible (plus a short tail for room echo / buffers).
    let speaking = player.is_playing()
        || player.last_audio_at().is_some_and(|t| t.elapsed() < Duration::from_millis(250));
    if lc.ending || !speaking || lc.barged {
        // Flush anything held back during playback as silence (it was echo).
        while let Some(old) = lc.holdback.pop_front() {
            lc.call.send(vec![0.0; old.len()], chunk_at);
        }
        if !lc.ending {
            lc.call.send(chunk, chunk_at);
        }
        return;
    }

    let mic = rms(&chunk);
    let barge = if args.headphones {
        speech
    } else {
        let play = player.recent_peak_rms(300);
        let predicted = *echo_gain * play;
        let loud = mic > (args.barge_ratio * predicted).max(0.01);
        if play > 0.005 {
            let ratio = mic / play;
            // Learn the speaker->mic coupling: fast down, slow up.
            *echo_gain = if ratio < *echo_gain {
                0.5 * *echo_gain + 0.5 * ratio
            } else if !loud {
                0.9 * *echo_gain + 0.1 * ratio
            } else {
                *echo_gain
            };
            *echo_gain = echo_gain.clamp(0.01, 4.0);
        }
        speech && loud
    };
    lc.speech_run = if barge { lc.speech_run + 1 } else { 0 };
    lc.holdback.push_back(chunk);
    if lc.speech_run >= 2 {
        player.stop();
        lc.barged = true;
        lc.speech_run = 0;
        lc.pending_audio.clear();
        println!("\x1b[1;31m[barge-in: playback stopped]\x1b[0m");
        // Hand the held-back audio (speech onset) to the session.
        while let Some(c) = lc.holdback.pop_front() {
            lc.call.send(c, chunk_at);
        }
        return;
    }
    while lc.holdback.len() > 3 {
        let old = lc.holdback.pop_front().unwrap();
        lc.call.send(vec![0.0; old.len()], chunk_at);
    }
}
