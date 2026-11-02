# Rust call core: `ah_voice::VoiceCallSession`

A local voice conversation built on Agent Harbor's own call core, the same
`VoiceCallSession` that `ah-rest-server` drives for persistent voice calls.
The microphone feeds 100 ms WAV chunks into the session; its VAD closes each
user turn, Whisper transcribes it, a responder asks the shared
[brain](../brain/README.md), TTS speaks the reply, and the `AssistantAudio`
event is played through the speakers.

```
mic (cpal, resampled to 16 kHz) ──► echo gate / barge-in detector (Silero)
        │ 100 ms WAV chunks
        ▼
VoiceCallSession::push_chunk ── VAD stream ─► closed segment
        │                        ASR  (whisper.cpp base, Metal)
        │                        responder ─► brain :8787 (SSE, text collected)
        │                        TTS  (Kokoro v1.0 via sherpa-onnx)
        ▼
VoiceCallEvent::{UserTurn, AssistantAudio, Ended} ──► speakers (cpal)
```

Nothing under `crates/` is changed. Everything the PoC adds plugs into the
core through its public traits (`AsrBackend`, `TtsBackend`, `VadBackend`,
`VoiceCallResponder`), and the ASR and TTS backends are built from an
`ah_voice::VoiceConfig` through `VoiceBackendRegistry`, the same way the REST
server's `build_voice_call_pipeline` does it.

## Run

The brain must be running (`../brain/run.sh`). Then:

```bash
./run.sh                    # the call starts immediately; say "goodbye" to hang up
./run.sh --headphones       # recommended: barge-in on any speech, no echo gate
./run.sh --wake Harbor      # wait for "Harbor, <request>"; idle 30 s ends the call
./run.sh --tts say          # macOS voice instead of Kokoro
./run.sh --help             # all options
```

`run.sh` downloads the models into `~/.cache/agent-harbor/voice-poc/rust-call-core/`
(about 550 MB: Whisper base 148 MB, Kokoro v1.0 fp32 350 MB, Silero VAD,
the 3.3M gigaspeech keyword spotter), builds the binary in this directory's
dev shell (`./flake.nix` over the voice-mode and repository shells, which
provide the pinned Rust toolchain and the Apple SDK 15) into the same cache
directory, and sets `DYLD_LIBRARY_PATH` for the
sherpa-onnx and onnxruntime dylibs that sherpa-onnx's build script downloads.
The first build takes about two minutes.

File test mode (no audio device is touched) feeds a WAV in real time and
writes the conversation, with each reply placed where its audio became ready:

```bash
say -o in.wav --data-format=LEI16@16000 "What is seven times eight?"
./run.sh --input-wav in.wav --output-wav out.wav
./run.sh --wake Harbor --input-wav wake.wav       # keyword spotting path too
./run.sh fake-brain --port 8788 &                 # canned replies, 300 ms / 600 ms
./run.sh --brain-url http://127.0.0.1:8788/v1 --input-wav in.wav
./run.sh --tts kokoro tts-bench                   # TTS speed on one sentence
```

Every turn prints a timing line measured from the end of your speech (the
VAD's speech-end sample, mapped back to the time it was captured):

```
turn 1: speech 1410 ms | end of speech -> vad close 606 | transcript 885 | brain 1st token 4026 | reply text 5017 | tts done 6398 | first audio played 6400 ms
```

## What to listen for

- **The silence after you stop talking.** This is the core's synchronous turn:
  nothing is heard until the brain's whole reply is written and the whole
  reply is synthesized. Short answers ("Fifty-six.") come back noticeably
  faster than long ones; a three-sentence answer waits for all three sentences.
- **Kokoro's voice** (`af_heart`; try `--voice am_michael`, `bf_emma`, …).
  Compare with `--tts say`.
- **End of turn.** A turn ends after 600 ms of silence (`--silence-ms`). A
  thinking pause longer than that cuts your sentence into two turns; there is
  no semantic end-of-turn model here (Pipecat's Smart Turn is the comparison).
- **Barge-in.** With `--headphones`, start talking over the assistant: playback
  stops after two consecutive 100 ms chunks of detected speech (about 0.3–0.4 s
  after you start, including Silero's onset delay), and what you say becomes
  the next turn. The held-back chunks are passed on, so your first words are
  not lost. Without
  headphones the mic is gated while the assistant speaks (there is no echo
  cancellation), and you have to be clearly louder than the speaker's echo
  (`--barge-ratio`, default 3x the predicted echo) to interrupt.
- **Talking while it thinks** is not an interruption: the core processes turns
  one at a time, so what you say is queued and answered after the current
  reply.
- **Wake mode.** "Harbor, what time is it in Tokyo?" after a short pause opens
  the call. "I like the name Harbor" (the name mid-sentence) is ignored: the
  keyword must start the utterance (no speech in the 400 ms before it).

## Backends chosen

| Role            | Choice                                                                                               | Why                                                                                                                                                                                                                                                                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| ASR             | whisper.cpp `base` through `ah_voice` `WhisperLocalProvider`, Metal on                               | `base` transcribes a 1–2 s turn in ~130–320 ms after the turn closes, which is affordable. It is chosen over `tiny` for robustness on real microphone audio; both were correct on `say` input. `--whisper-model tiny` and `small` (downloaded on demand) are available. Metal is enabled through Cargo feature unification (`whisper-rs/metal`). |
| TTS             | Kokoro v1.0 fp32 (sherpa-onnx), voice `af_heart`, engine created once by the PoC (`CachedKokoroTts`) | Clearly the best-sounding local option. fp32 is about 2x faster than int8 on the M1 CPU. `--tts kokoro-core` uses `ah_voice`'s `SherpaOnnxTtsBackend` unchanged, which re-creates the engine on every call (about +1.2 s per turn). `--tts say` is the fallback.                                                                                 |
| VAD (turns)     | Silero through sherpa-onnx, implemented as an `ah_voice::VadBackend` in the PoC                      | The core's `ThresholdVadBackend` treats any single sample above an amplitude as speech. That works on `say` files, but a real room's noise floor keeps it from closing turns reliably. `--vad threshold` uses it.                                                                                                                                |
| Barge-in / echo | A second Silero instance plus an energy test against what is being played                            | There is no AEC (see limitations).                                                                                                                                                                                                                                                                                                               |
| Wake word       | sherpa-onnx KWS, zipformer gigaspeech 3.3M, keywords tokenized from `bpe.model` at runtime           | The utterance-initial rule is that no speech is detected in the 400 ms before the keyword. The call receives the utterance from its onset, and the name is stripped from the first transcript with fuzzy matching ("Harbour", "Harper").                                                                                                         |

## Measured

The machine is an M1 Pro with 16 GiB. **Every number below was taken while
other voice prototypes were building and running in parallel**, with the load
average between 15 and 29 on 10 cores. TTS times in particular are inflated
by 2–3x: `say` alone took 3 s for one sentence during these runs. Treat these
figures as upper bounds and re-run `tts-bench` and the file mode on an idle
machine.

**Per turn, file mode, fake brain** (first token 300 ms, full reply 600 ms).
All times are from the end of speech; Whisper base, Kokoro fp32 cached, Silero VAD.

| Turn                                      | VAD closes turn | Transcript | Reply text | TTS done = audio ready | Reply audio |
| ----------------------------------------- | --------------- | ---------- | ---------- | ---------------------- | ----------- |
| "What is seven times eight?"              | 606–618 ms      | 745–970 ms | 1.4–1.7 s  | 5.1–7.0 s              | 6.1 s       |
| "Say hi to the team in one sentence."     | 614–688 ms      | 760–990 ms | 1.4–1.6 s  | 4.1–7.1 s              | 6.8 s       |
| "That's all. Goodbye." (answered locally) | 602 ms          | 740–860 ms | —          | 1.6–2.6 s              | 1.8 s       |

The fake reply is two sentences long (6 s of audio), and synthesizing all of
it before playback is what dominates: 3–5.5 s of TTS against well under
1 s for everything else.

**Per turn, real brain** (Claude Code over ACP, warm):

| Turn                                             | Transcript | Brain first token | Reply text | Audio ready | Reply                 |
| ------------------------------------------------ | ---------- | ----------------- | ---------- | ----------- | --------------------- |
| "What is seven times eight?"                     | 885 ms     | 4.0 s             | 5.0 s      | 6.4 s       | "Fifty-six." (1.0 s)  |
| "Say hi to the team in one sentence."            | 934 ms     | 5.7 s             | 6.0 s      | 9.5 s       | a 3.8 s question back |
| "Harbor, what is seven times eight?" (wake path) | 761 ms     | 3.3 s             | 3.4 s      | 3.9 s       | "Fifty-six." (1.0 s)  |

"Audio ready" is when the `AssistantAudio` event comes out of the session.
In live mode the player hands the first sample to CoreAudio within one
callback (about 10 ms) after that.

**TTS speed** (`tts-bench`, one 4.6 s sentence, three runs, warm):

| Backend                                                                 | Time to synthesize | Engine creation          |
| ----------------------------------------------------------------------- | ------------------ | ------------------------ |
| Kokoro fp32, engine cached (default)                                    | 2.0–2.4 s          | 2.8 s once               |
| Kokoro int8, engine cached                                              | 4.7–6.0 s          | 2.5 s once               |
| Kokoro fp32 via `ah_voice` `SherpaOnnxTtsBackend` (re-created per call) | 3.4–3.7 s          | every turn, about +1.2 s |
| macOS `say` (PoC wrapper)                                               | 2.3–3.2 s          | —                        |

On an idle M1 Pro, `say` writes such a sentence in a few hundred
milliseconds, so expect the Kokoro figures to drop severalfold as well.

**ASR:** Whisper base needs 130–320 ms after the VAD closes a 1–2 s turn
(Metal), and `tiny` needs 80–110 ms. Both transcribed the `say` test inputs
correctly. Base is the default for robustness on real microphone audio; this
was not measured.

**Startup:** model loading takes 1.4–5 s (Whisper about 1.1 s including its
SHA-256 check, Kokoro 0.8–4 s), plus warm-up of 0.15–1.1 s for ASR and
0.4–2.6 s for TTS. Under heavy load the first Whisper load once took 14 s.

**Memory:** peak RSS is 830–1020 MiB with Whisper base, Kokoro fp32, two Silero
instances and the keyword spotter (`getrusage`, printed at exit). It is
about 650 MiB with Kokoro int8, and 250 MiB for Whisper with `say`.

## Limitations

- **No streaming anywhere in the turn.** `VoiceCallSession::push_chunk` runs
  ASR, then the responder, then TTS, and returns all events at the end. The
  brain's SSE stream is consumed to measure its first token, but the core only
  accepts complete text. That makes latency = VAD hangover + ASR + **whole
  reply** + **whole TTS**.
- **No barge-in into the brain.** A turn cannot be cancelled while the brain is
  thinking, because the session is busy inside `push_chunk`. Barge-in only stops
  playback.
- **No echo cancellation.** Use headphones. On speakers the mic is replaced by
  silence while the assistant talks unless your voice is clearly louder than
  the echo, and the echo estimate adapts per call.
- **End of turn is silence only** (600 ms). It is either sluggish or cuts off
  slow speakers.
- Live captions are printed from wrappers around the backends, because the
  session's own events arrive only after the turn's TTS is done.
- Whisper pads every utterance to its 30 s window, so short turns are not
  cheaper to transcribe.
- macOS only (cpal output must be f32; the dylib path uses `DYLD_LIBRARY_PATH`).
  The interactive mode was not run by the agent that built this, because audio
  must not be played aloud. The file mode, wake path, fake brain and real
  brain were all exercised.

## Core issues found

These are bugs or rough edges in `crates/ah-voice` and the REST wiring, worked
around in the PoC and not fixed:

1. `SystemTtsBackend` (`tts.rs`, `run_system_tts_command`) runs
   `say --file-format=WAVE -o out.wav`. On macOS 26 this fails with
   `Opening output file failed: fmt?`. It needs `--data-format=LEI16@22050`.
   It also passes `TtsOptions.voice` straight to `say -v`, so a Kokoro voice id
   breaks it. The PoC's `SayTts` is the fixed version, and `--tts say-core`
   reproduces the failure.
2. `SherpaOnnxTtsBackend::synthesize` builds a new `OfflineTts` on every call,
   and `SherpaOnnxOfflineTransducerAsrBackend::transcribe` does the same with
   its recognizer. For Kokoro fp32 that adds about 1.2 s to every turn (see
   the TTS table). For Parakeet TDT 0.6B it would be worse. Both should cache
   the engine behind a `Mutex` or `OnceLock`.
3. `ThresholdVadBackend` is a per-sample amplitude gate, and `OnnxVadBackend`
   is a stub ("inference is not wired"). There is no usable neural VAD in the
   core, even though sherpa-onnx's Silero is already a dependency behind
   `sherpa-onnx-runtime`. The PoC's `SileroVadBackend` (`src/backends.rs`) is
   about 150 lines and could move into `vad.rs`.
4. `required_leader_on_first_turn` needs a leader and a suffix ("Harbor,
   please"). A turn rejected by the leader check makes `push_chunk` return
   `Err`, but the turn index has already been consumed, so the next utterance
   is turn 2 and skips the leader check entirely.
5. `VadStreamOutput.open_segment` ("the user is speaking now") is computed but
   never surfaced, so a transport cannot implement barge-in from the session.
   It has to run a second VAD, as this PoC does.

## What `VoiceCallSession` needs for streaming replies and TTS

In order of payoff:

1. **Make the turn asynchronous.** `push_chunk` should only feed the VAD and
   return at once. A closed segment should spawn the turn as a task whose
   events go out through a channel, for example
   `VoiceCallSession::events() -> impl Stream<Item = VoiceCallEvent>`. Audio
   then keeps flowing while a turn is in progress, which is what makes
   interruption possible.
2. **Fine-grained events:** `SpeechStarted { sample }` (from
   `open_segment` transitions), `UserTurn` right after ASR,
   `AssistantTextDelta`, `AssistantAudioChunk { turn, seq, pcm, last }`,
   `TurnCancelled`, and `AssistantInterrupted { turn, played_ms }` so the
   transcript records what the user actually heard.
3. **A streaming responder:**
   `VoiceCallResponder::respond_stream(turn) -> BoxStream<Result<String>>`,
   where dropping the stream cancels the turn (the brain already treats a
   hung-up request as `session/cancel`).
4. **Sentence-level TTS pipelining:** split the text deltas at sentence or
   clause boundaries and synthesize each sentence as soon as it is complete,
   while the previous one plays. sherpa-onnx's `generate_with_config` already
   takes a per-chunk callback, which would give `TtsBackend::synthesize_stream`
   almost for free.
5. **Barge-in policy in the session:** on `SpeechStarted` while a turn is in
   flight or audio is unplayed, cancel the responder and TTS and tell the
   transport to flush its playback. To make this work on speakers, accept a
   far-end reference (`push_playback_reference(pcm)`) so the session can gate
   or cancel echo itself. On macOS, a capture path through the
   VoiceProcessingIO audio unit, which has built-in AEC, would be simpler.
6. Cache model engines in the backends (issue 2 above), and keep turn-taking
   (VAD hangover or a semantic end-of-turn model) separate from segmentation.

With 1–4, time to first audio would become VAD hangover + ASR + the brain's
first sentence + one sentence of TTS (about 0.3–0.6 s for Kokoro) instead of
the whole reply plus the whole TTS. In the real-brain runs above that would
have saved roughly 1.5–4 s per turn.
