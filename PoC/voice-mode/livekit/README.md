# LiveKit Agents candidate

A voice conversation built on [LiveKit Agents](https://docs.livekit.io/agents/)
(Python, `livekit-agents` 1.8.6), with everything running on the Mac:

```
mic ─► Silero VAD ─► Whisper small.en (mlx-whisper, GPU) ─► LiveKit turn detector ─► brain ─► Kokoro-82M (mlx-audio, GPU) ─► speaker
                                                            (multilingual, CPU)      (BRAIN_URL)
```

LiveKit provides the session logic: turn taking, endpointing, interruptions
(barge-in), the transcript, and the browser transport through a local
`livekit-server --dev`. This directory adds the parts LiveKit has no local
plugin for: Whisper and Kokoro as in-process `stt.STT` / `tts.TTS` classes
(`local_speech.py`).

## Run it

Start the brain first (`../brain/run.sh`), or add `--fake-brain` to any
command below to use the canned stand-in in `fake_brain.py` (port 8797).

```sh
cd PoC/voice-mode/livekit
./run.sh setup          # first time only: venv + ~1.5 GB of models (also done automatically)
./run.sh                # browser mode: LiveKit dev server + agent + web page
./run.sh console        # terminal mode: Mac microphone and speakers, no server
./run.sh selftest       # headless: WAV in, WAV out, latency table; makes no sound
```

`run.sh` gets `uv`, Python 3.12 and `livekit-server` from `./flake.nix`
(entered through `../dev-shell.sh`), puts the virtual environment and all
models under
`~/.cache/agent-harbor/voice-poc/livekit/`, and stops everything it started
on Ctrl-C.

**Browser mode** (recommended). Wait for the agent to log `registered worker`
(about 15 s: the models are loaded and warmed before the worker registers),
then open **<http://localhost:8790>** in Chrome or Safari, click _Connect_, and
allow the microphone. The agent says "Hi, I'm listening." Each _Connect_
creates a new room, and the agent joins it. The browser does echo
cancellation, so speakers work, although headphones are still better. In the
rare case where no agent joins within a few seconds, click _Disconnect_ and
then _Connect_ again.

**Console mode** uses LiveKit's terminal console, which includes WebRTC echo
cancellation. Headphones are still the safer choice. macOS asks for microphone
permission for the terminal app the first time.

Settings, all optional: `BRAIN_URL` (default `http://127.0.0.1:8787/v1`),
`TURN_DETECTOR` (`multilingual`, the default, or `en`, `audio`, `vad`),
`STT_MODEL` (default `mlx-community/whisper-small.en-mlx`. For example,
`mlx-community/whisper-large-v3-turbo` is more accurate but about 3x slower),
`TTS_VOICE` (Kokoro voice, default `af_heart`), `GREETING` (empty turns it
off), and `GPU_WARMER=0`.

## What to listen for

- **Pauses mid-sentence.** Say "I was wondering… (one-second pause) …what
  the capital of Bulgaria is". The turn detector should wait for the rest
  instead of answering "I was wondering".
- **Barge-in.** Talk over a long answer. The agent should stop about half a
  second after you start (LiveKit's default minimum interruption is 0.5 s of
  speech) and answer the new request. A cough or a short "mm-hm" should not
  stop it.
- **Response gap.** About 0.8 s after you stop speaking, your words have been
  transcribed and the turn is committed. The rest of the wait is the brain
  plus about 0.3 s of speech synthesis.
- **Voice quality.** Kokoro `af_heart` is synthesized one clause or sentence
  at a time. Listen for the seams between chunks.

## How it is put together

| File              | What it does                                                                                                                                                                                    |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent.py`        | `AgentServer` + `AgentSession`: Silero VAD, Whisper STT, turn detector, `openai.LLM(base_url=BRAIN_URL)`, Kokoro TTS. VAD interruption, no preemptive generation. Logs a latency line per turn. |
| `local_speech.py` | `WhisperSTT` and `KokoroTTS` (MLX, each on its own thread), `ClauseTokenizer`, `GpuWarmer`.                                                                                                     |
| `selftest.py`     | Runs the same session with a WAV "microphone" and a simulated speaker that honours interruptions.                                                                                               |
| `web.py`          | One-page browser client (livekit-client from a CDN) and a token endpoint for the dev server.                                                                                                    |
| `fake_brain.py`   | OpenAI-compatible SSE stand-in: a canned 2–3 sentence reply, 300 ms to the first token, then one word every 40 ms.                                                                              |

Design choices, and the reasons for them:

- **In-process STT/TTS instead of local OpenAI-compatible speech servers.**
  This means fewer processes and no HTTP or encoding hop. Both models run on
  the Apple GPU through MLX. In isolated benchmarks, Whisper small.en takes
  0.23 s for a 4 s utterance (large-v3-turbo takes 0.8 s), and Kokoro-82M
  produces the first audio of a sentence in 0.12–0.2 s. kokoro-onnx on the CPU
  was 2–4x slower (int8 0.56 s, fp32 1.4 s for a short sentence), so it was
  dropped. Both models are non-streaming. LiveKit wraps the STT with the VAD,
  so each utterance is transcribed once, at end of speech. The TTS gets a
  sentence stream.
- **Multilingual turn detector, not the English one.** Whisper ends every
  fragment with a period. The English model scores "I was wondering." at
  0.13, which counts as "done" against its 0.011 threshold, and it answered
  mid-sentence. The multilingual model strips punctuation and scores the same
  fragment at 0.001, so it waits. It costs about 25 ms per prediction on the
  CPU.
- **Consecutive user messages are merged** before the brain call. If the user
  resumes speaking after a turn was committed, LiveKit cancels the pending
  reply and records the continuation as a second user message. The brain reads
  only the last user message, so `llm_node` folds the two into one ("I was
  wondering. What the capital of Bulgaria is.").
- **Clause chunking for TTS.** The real brain streams in bursts and writes
  long sentences. Synthesis starts at the first comma or semicolon once the
  clause has at least 16 characters, instead of waiting for the full stop.
- **GPU warm pings.** After a few seconds of idle time, the first MLX
  inference was 2–10x slower (Whisper took 0.5–3 s instead of 0.23 s). While
  the user is speaking, a throw-away Whisper encoder pass runs every 1.5 s, and
  a throw-away "Hm." synthesis runs once the transcript is ready. With the fake
  brain, this lowered first audio from 1.9–2.3 s to 1.3–1.7 s.
- **Interruption mode `vad`.** LiveKit's default `adaptive` mode and its
  `turn-detector-v1` are LiveKit Cloud inference. `TURN_DETECTOR=audio` selects
  the local audio model `turn-detector-v1-mini` instead, but it was not
  evaluated here.

## Measured (M1 Pro, 16 GB, other prototypes running at the same time)

Latencies are measured from the true end of speech (selftest) or from the
end of speech as estimated by the VAD (live/browser log line). Whisper
small.en, Kokoro bf16, `af_heart`, GPU warmer on.

| Path                                                                    | Transcript  | Turn committed | First brain token | First reply audio              |
| ----------------------------------------------------------------------- | ----------- | -------------- | ----------------- | ------------------------------ |
| selftest, fake brain (3 runs × 3 turns)                                 | 0.71–0.81 s | 0.76–1.5 s     | +0.31 s           | **1.34–2.32 s** (typ. 1.4–1.7) |
| selftest, real brain (Claude Code via `../brain`)                       | 0.69–0.81 s | 0.75–1.15 s    | 1.67–3.17 s       | **2.67–4.91 s**                |
| browser path (Python client through `livekit-server --dev`), fake brain | 1.07–1.79 s | 1.26–2.26 s    | 1.63–2.57 s       | **2.09–3.12 s**                |
| browser path, real brain                                                | 1.08 s      | 1.21 s         | 3.06 s            | **3.71 s**                     |

- Where the time goes, with a warm GPU: VAD silence 0.4 s, Whisper
  0.18–0.31 s, turn-detector commit 0.03–0.15 s (up to 3 s when the sentence
  sounds unfinished), brain, and then Kokoro's first chunk in 0.12–0.27 s.
  With the real brain, the first token to first audio adds 0.6–1.7 s, because
  the brain sends its text in bursts and the first clause has to finish.
- Barge-in: playback stopped 0.5–0.6 s after the interrupting speech began, in
  every selftest run.
- Peak RSS: 1.4–2.8 GB for the single selftest process, which holds every
  model including the turn detector. The browser worker runs a main process, a
  turn-detector inference process (about 0.2 GB), and one pre-warmed job
  process. A new warm process is spawned as soon as one is taken.
- Startup: 10–17 s to load and warm the models. The first run also downloads
  about 1.5 GB.

Each `./run.sh selftest` writes
`~/.cache/agent-harbor/voice-poc/livekit/selftest/conversation.wav` (left
channel: user, right channel: agent, on a real time axis, interruptions
included) and `reply-N.wav`.

## Known limitations

- **STT is not streaming.** Whisper runs once per VAD segment, so there are no
  interim transcripts, and the 0.4 s of VAD silence plus about 0.25 s of
  Whisper is the latency floor before the turn detector can act. A streaming
  model would let preemptive generation start earlier. Preemptive generation
  is off, because speculative requests would leave stray user messages in the
  brain's single session.
- The browser page loads `livekit-client` from jsDelivr, so the browser needs
  internet for that one script. Media and models stay local.
- Console mode was not run during development, to avoid playing sound. Only
  the browser path (with a Python client in place of the browser) and the
  selftest were run.
- LiveKit 1.8 marks the Python `dev`/`console` CLI as deprecated in favour of
  `lk agent …`. Both still work, and this prototype uses them to avoid
  another dependency.
- One observed oddity: twice, the dev server reported "no servers available"
  for the first room after the worker had registered. The next _Connect_
  worked. The cause was not found.
- Latencies vary noticeably while other GPU-heavy prototypes run at the same
  time on the same Mac.

## Versions

livekit-agents / plugins-openai / plugins-silero / plugins-turn-detector
1.8.6, livekit (rtc) 1.1.20, livekit-api 1.2.1, livekit-server 1.13.7
(nixpkgs), mlx 0.32.3, mlx-whisper 0.4.3, mlx-audio 0.5.8, misaki 0.9.4,
onnxruntime 1.31.0. Models: `mlx-community/whisper-small.en-mlx`,
`mlx-community/Kokoro-82M-bf16` (voice `af_heart`),
`livekit/turn-detector` `v0.4.1-intl` (multilingual, q8 ONNX), and the Silero
VAD bundled with the plugin.
