# Cloud speech backends

No API keys are available yet (ChatGPT, Gemini and Claude subscriptions do
not include API access). This page records the exact endpoints so that a key
is the only thing missing. `backends.json` has matching entries;
`bench.py openai`, `bench.py openai-mini` and `bench.py groq` run them when
the key variable is set and print `SKIPPED (… is not set)` otherwise.

```bash
OPENAI_API_KEY=sk-...  ./run.sh bench openai
GROQ_API_KEY=gsk_...   ./run.sh bench groq
./run.sh bench all     # every backend; cloud ones skip without keys
```

## OpenAI

Base URL `https://api.openai.com/v1`, header `Authorization: Bearer $OPENAI_API_KEY`.

| Capability | Endpoint                     | Models                                                     | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ---------- | ---------------------------- | ---------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| STT        | `POST /audio/transcriptions` | `gpt-4o-transcribe`, `gpt-4o-mini-transcribe`, `whisper-1` | multipart `file`, `model`, `language`, `prompt`, `response_format` (`json`/`text`; `verbose_json` only on `whisper-1`). `stream=true` gives SSE text deltas on the gpt-4o models. 25 MB per file.                                                                                                                                                                                                                                                   |
| TTS        | `POST /audio/speech`         | `gpt-4o-mini-tts`, `tts-1`, `tts-1-hd`                     | JSON `model`, `input`, `voice` (`alloy`, `ash`, `ballad`, `coral`, `echo`, `fable`, `nova`, `onyx`, `sage`, `shimmer`, `verse`), `response_format` `pcm` = raw 16-bit 24 kHz mono, sent chunked as it is generated. `instructions` (tone) on `gpt-4o-mini-tts` only. `stream_format: "sse"` returns base64 audio events instead of bytes. Do not send `stream: true`: it is not an OpenAI parameter (bench.py omits it via `"stream_flag": false`). |
| Talker     | Realtime API (WebSocket)     | `gpt-realtime`, `gpt-realtime-mini`                        | see `../conductor-design.md`; not part of this directory.                                                                                                                                                                                                                                                                                                                                                                                           |

## Groq

Base URL `https://api.groq.com/openai/v1` (OpenAI-compatible), header
`Authorization: Bearer $GROQ_API_KEY`. Free tier available with rate limits.

| Capability | Endpoint                     | Models                                                                   | Notes                                                                                                                                             |
| ---------- | ---------------------------- | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| STT        | `POST /audio/transcriptions` | `whisper-large-v3-turbo` (fast, cheap), `whisper-large-v3`               | same multipart fields as OpenAI; `json`, `text`, `verbose_json`. Typically the lowest-latency cloud Whisper.                                      |
| TTS        | `POST /audio/speech`         | `canopylabs/orpheus-v1-english` (voices e.g. `troy`, `hannah`, `austin`) | `response_format` **`wav` only** (no raw PCM); bench.py strips the WAV header (`"tts_format": "wav"`). It replaced the earlier PlayAI TTS models. |

## Gemini

Gemini's OpenAI-compatible layer (`https://generativelanguage.googleapis.com/v1beta/openai/`)
covers chat completions, embeddings and images, **not** `/audio/speech` or
`/audio/transcriptions`. Options:

- **STT**: chat completions with an `input_audio` content part (base64 WAV)
  and a "transcribe this" prompt, e.g. `gemini-2.5-flash`. Works through the
  OpenAI SDK but is not the transcription API, so the conductor would need a
  small adapter (or a proxy that maps `/audio/transcriptions` onto it).
- **TTS**: the native Gemini API (`models/gemini-2.5-flash-preview-tts:generateContent`
  with `responseModalities: ["AUDIO"]`), returns base64 PCM 24 kHz. Not
  OpenAI-shaped; needs an adapter.
- **Talker**: Gemini Live (its own WebSocket protocol); an adapter in the
  conductor is already planned (`../conductor-design.md`).

The Gemini API free tier is the no-cost option, but only through adapters;
`backends.json` therefore has no Gemini entry.
