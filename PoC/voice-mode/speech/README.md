# Speech services (STT + TTS)

The voice prototype's speech-to-text and text-to-speech, behind OpenAI's two
audio APIs (`../conductor-design.md`, "One protocol per capability"), so
where they run is just a URL:

- `POST /v1/audio/transcriptions`: multipart `file` (wav/flac/ogg/mp3),
  `model`, `language`, `prompt`, `response_format` (`json` | `text` |
  `verbose_json`). Whole utterance in, `{"text": …}` out.
- `POST /v1/audio/speech`: JSON `model`, `input`, `voice`, `speed`,
  `response_format`. `pcm` = raw PCM16 mono 24 kHz, sent chunked as it is
  generated.

## Endpoints

| Backend       | STT                                                                                                                                      | TTS                                                                                          | Where                    |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- | ------------------------ |
| local         | `http://127.0.0.1:8771/v1`, MLX Whisper `small` (default; any of `tiny`, `small`, `small.en`, `distil`, `turbo`, `turbo-q4`, `large-v3`) | same URL, `kokoro` (Kokoro-82M bf16, mlx-audio, default) or `pocket` (Pocket TTS, mlx-audio) | `run.sh` on the Mac      |
| gpu           | `http://gpu-server-002.home.arpa:8771/v1`, Speaches, `deepdml/faster-whisper-large-v3-turbo-ct2` (or `Systran/faster-whisper-large-v3`)  | `http://gpu-server-002.home.arpa:8772/v1`, Kokoro-FastAPI, model `kokoro`                    | Docker on GPU 1          |
| gpu (alt TTS) | —                                                                                                                                        | `http://gpu-server-002.home.arpa:8771/v1`, Speaches `speaches-ai/Kokoro-82M-v1.0-ONNX`       | same container as STT    |
| cloud         | OpenAI, Groq                                                                                                                             | OpenAI, Groq (WAV only)                                                                      | see [cloud.md](cloud.md) |

`backends.json` lists these with model and voice names; the conductor can
read it. NetBird fallback for the gpu host: `100.83.55.181`.

## Running

```bash
./run.sh                         # local server on 127.0.0.1:8771 (Whisper small + Kokoro preloaded)
./run.sh --stt-model turbo-q4 --tts-model pocket --host 0.0.0.0
./run.sh bench local             # or: gpu, gpu-large-v3, gpu-speaches-tts, local-pocket, openai, groq, all
./run.sh bench http://host:port/v1 --tts-url http://host:port/v1 --stt-model … --tts-model … --voice …

gpu/deploy.sh                    # (re)deploy both containers over ssh, wait, warm up
gpu/deploy.sh status|logs|down
```

`run.sh` enters `../flake.nix`'s shell through `../dev-shell.sh` (direnv; the
first load in a fresh worktree evaluates the repository's shell too, which
takes minutes, and nix-direnv caches it afterwards). `./run.sh bench` runs
`bench.py` in its own environment, httpx only (`bench.py.lock`), not the
server's venv. Venv, uv cache, Hugging Face models and bench WAVs:
`~/.cache/agent-harbor/voice-poc/speech/`. Requests may name any model; it
loads on first use and stays loaded. OpenAI names work too: `whisper-1` and
`gpt-4o-*transcribe` mean the default Whisper, `tts-1`/`gpt-4o-mini-tts` the
default TTS, and OpenAI voice names map to Kokoro voices (`alloy` → `af_alloy`,
`nova` → `af_nova`, …).

`bench.py` never plays or records audio: inputs come from `say -o` (16 kHz
WAV files), outputs are saved as WAVs. It reports TCP connect time, STT
latency per request with word error rate against the script, and for TTS
the time to the first audio byte, total time and real-time factor
(synthesis time / audio length). The first run of each backend is a warm-up.

### What runs on gpu-server-002

| Container | Image                                                 | Port | GPU                | Data                             |
| --------- | ----------------------------------------------------- | ---- | ------------------ | -------------------------------- |
| voice-stt | `ghcr.io/speaches-ai/speaches:0.9.0-rc.3-cuda-12.6.3` | 8771 | `nvidia.com/gpu=1` | volume `voice-stt-hf` (HF cache) |
| voice-tts | `ghcr.io/remsky/kokoro-fastapi-gpu:v0.9.0-cu128`      | 8772 | `nvidia.com/gpu=1` | models baked into the image      |

Both `--restart unless-stopped`, `--cpu-shares 8192`, bound to 0.0.0.0.
Speaches keeps models loaded (`STT_MODEL_TTL=-1`); GPU 1 holds about
7.8 GB with both Whisper models and both Kokoros loaded. GPU 0 (talker) and
other services are untouched; `llm-serve` stays stopped.

## Measured (2026-10-20)

Inputs: "Yes, go ahead." (1.3 s), "Harbor, ask the PA to move my meeting
with [a first name] to Thursday." (3.7 s), a 7.2 s sentence, and a 4.5 s one
in a male voice. The first name is an uncommon one, so the WER column below
notes which models misspelt it. Numbers are warm runs.

**gpu** (from the Mac over the LAN; ping 3.3 ms min / 6.4 ms avg, TCP
connect 7–10 ms; NetBird 4.5 / 47 ms avg, jittery):

| STT model      | 1.3 s  | 3.7 s       | 7.2 s       | 4.5 s       | WER                                |
| -------------- | ------ | ----------- | ----------- | ----------- | ---------------------------------- |
| large-v3-turbo | 0.30 s | 0.32–0.38 s | 0.38–0.41 s | 0.31–0.38 s | 0 except the first name (misspelt) |
| large-v3       | 0.33 s | 0.48 s      | 0.67 s      | 0.55 s      | 0 (all four exact)                 |

"Harbor" and "PA" were right everywhere. Server-side inference is about a
third of each request for turbo (0.27–0.35 s for the 7.2 s file); the rest
is request handling on a host whose CPUs are busy with CI builds (load ~45
on 24 cores). Raising the containers' CPU weight cut STT from 0.5–0.8 s to
0.3–0.4 s; it still drifts up to 0.4–0.6 s (turbo) and 0.7–1.1 s (large-v3)
when the CI load peaks.

| TTS                          | first byte  | total (9.5 s of audio) | RTF        |
| ---------------------------- | ----------- | ---------------------- | ---------- |
| Kokoro-FastAPI (:8772)       | 0.07–0.14 s | 0.13–0.17 s            | 0.013–0.03 |
| Speaches Kokoro ONNX (:8771) | 0.35–0.49 s | 0.51 s                 | 0.05–0.11  |

Speaches sends its audio in one piece (first byte ≈ total); Kokoro-FastAPI
streams and is 3–5× faster, hence the separate TTS container.

**local** (M1 Pro 16 GB, measured while the machine was swapping hard:
34 of 35 GB swap in use, 55–80 % of CPU time in the kernel):

|                        | result                                                                                                           |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------- |
| STT Whisper small      | 0.56 s best for the 7.2 s file, typically 1–8 s, up to 56 s while paging; WER 0 except the first name (misspelt) |
| STT Whisper turbo-q4   | 0.83 s best for 7.2 s, same paging spikes; the first name misspelt                                               |
| TTS Kokoro (mlx-audio) | first byte 2.3–15 s, RTF 0.27–4 under paging                                                                     |
| TTS Pocket (mlx-audio) | first byte 0.10–0.84 s, RTF 0.25–0.5                                                                             |

These are the machine's state, not the models': the same Whisper small.en
and Kokoro measured 0.23 s per 4 s utterance and 0.12–0.2 s to first audio
in `../livekit` under lighter load. Re-run `./run.sh bench local` on an idle
Mac before drawing conclusions. Whisper `small` stays the default: it is the
smallest that got every word but the name right, and turbo-q4 was slower here.

All synthesized WAVs were transcribed back by the gpu Whisper and matched
their text.

**cloud**: not measured (no API keys); `bench.py` skips with a message.

## Known limits

- Local server: `response_format` is `pcm` or `wav` only (no mp3/opus);
  no streamed transcription (whole utterance, like the conductor uses it);
  one MLX worker thread, so requests are served one at a time. Kokoro streams
  per sentence (first audio after the first sentence is synthesized); Pocket
  streams within a sentence (0.25 s chunks).
- `mlx_audio.server` (mlx-audio's own OpenAI-style server) was evaluated
  and not used: transcriptions default to NDJSON instead of JSON, streaming
  TTS needs a non-OpenAI `stream` flag and streamed WAV repeats a header per
  chunk, model names must be HF repo ids (no `whisper-1`/`tts-1`), and there
  is no `/health`. `server.py` is a thin layer over the same mlx-audio
  models plus mlx-whisper.
- Speaches 0.9.0-rc.3 still runs its Silero VAD on every request
  (`_UNSTABLE_VAD_FILTER` cannot be set from the environment, and the
  `vad_filter=false` form field made no difference); it removes nothing from
  clean utterances. It logs a harmless "Unexpected streaming transcription
  response type" error per request.
- Use the `<host>.home.arpa` names, not `<host>.local`. The mDNS name also
  resolves to the host's link-local IPv6 address, listed first, and nothing
  listens there: Python's `socket.create_connection` (httpx, websockets)
  waits about 1 s on it before it tries IPv4. Measured from m4 on
  2026-11-02 (5 connections each to gpu-server-002 :8771): 1.008–1.012 s per
  connection to `gpu-server-002.local`, 0.004–0.009 s to
  `gpu-server-002.home.arpa`, which resolves to IPv4 only (curl, with Happy
  Eyeballs, loses 0.2 s per connection instead). Keep one HTTP client
  (connection reuse) in the conductor anyway.
- Groq TTS returns WAV only; Gemini has no OpenAI-compatible audio endpoints
  (cloud.md).
