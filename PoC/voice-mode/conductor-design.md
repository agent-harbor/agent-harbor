# Talker + brain: the conversational voice prototype

The target architecture for Agent Harbor's voice mode, as a prototype that
can run each part on the Mac's GPU (local), on the home fleet's RTX 3090
servers (gpu) or on a cloud service (cloud). Earlier findings: the cascaded
demos (Pipecat, LiveKit) spend most of each turn waiting for the agent;
the agent (Claude Code over ACP) takes 1.5–5 s to its first words.

## Architecture

```
mic ─► VAD / turn detection ─┬─► TALKER (speech-to-speech) ───────────► speaker
                             │      ▲ conversation items: brain notes
                             │      │ text side channel: what it said ─┐
                             └─► STT ─► BRAIN (agent, thinks in parallel) ◄┘
                                          shared conversation record
```

- **Talker**: a speech-to-speech model that owns the spoken conversation. It
  hears the user's audio directly, replies at once, keeps small talk going,
  says "let me check" for real work, and speaks the brain's findings in its
  own voice when they arrive. It must take a text system prompt and accept
  text inserted into its conversation, and it must report the text of what
  it says (its side channel).
- **Brain**: the warm agent session (`brain/`, Claude Code over ACP by
  default). It receives the user's words (from STT) and everything the talker
  said, in parallel with the talker, decides whether there is work to do, and
  posts short findings back. It never speaks directly.
- **Conductor**: the program that owns the microphone and speaker, runs
  turn detection, fans the user's audio out to the talker and the STT, keeps
  the shared conversation record, forwards the talker's side channel to the
  brain, and inserts the brain's findings into the talker's conversation. It
  prints a live, timestamped event timeline (the Pipecat demo's format).

## One protocol per capability

Every swappable part speaks an existing, widely implemented protocol, so
"where it runs" is a URL in the configuration.

| Part   | Protocol                                                           |
| ------ | ------------------------------------------------------------------ |
| Talker | OpenAI **Realtime** API over WebSocket (subset below)              |
| STT    | OpenAI `POST /v1/audio/transcriptions` (whole utterance)            |
| TTS    | OpenAI `POST /v1/audio/speech` (streamed PCM), for text-only talkers |
| LLM    | OpenAI `POST /v1/chat/completions` (streaming)                      |

### Realtime subset the talker servers implement

Client → server: `session.update` (instructions, voice, `turn_detection:
null` — the conductor does turn detection), `input_audio_buffer.append`
(base64 PCM16 mono 24 kHz), `input_audio_buffer.commit`,
`input_audio_buffer.clear`, `conversation.item.create` (role `user` or
`system`, `input_text` content: how brain findings arrive),
`response.create` (optionally with `instructions`), `response.cancel`.

Server → client: `session.created`, `session.updated`, `error`,
`input_audio_buffer.committed`, `conversation.item.created`,
`response.created`, `response.audio.delta` (base64 PCM16 24 kHz),
`response.audio_transcript.delta` (the side channel), `response.audio.done`,
`response.audio_transcript.done`, `response.done`.

That is the same protocol as OpenAI's own Realtime API, so the cloud path is
a URL and a key; Gemini Live (its own protocol) gets an adapter in the
conductor.

## Backends

| Part   | local (M1 Pro, MLX/MPS)                | gpu (gpu-server-002, 2× RTX 3090, Docker) | cloud                                 |
| ------ | -------------------------------------- | ----------------------------------------- | ------------------------------------- |
| Talker | small speech-to-speech model (≤ 3 GB)  | larger speech-to-speech model             | OpenAI Realtime; Gemini Live (adapter) |
| STT    | mlx-whisper                            | faster-whisper large-v3 (OpenAI API)      | OpenAI / Groq transcription           |
| TTS    | Kokoro / Pocket TTS                    | Kokoro (OpenAI API)                       | OpenAI / ElevenLabs                   |
| Brain  | Claude Code session (`brain/`)         | (same; its fast LLM can be gpu-server-001 `local-default`) | (same)                |

Subscriptions do not grant API access (ChatGPT, Gemini and Claude plans are
separate from API billing). The cloud talker therefore needs an API key; the
Gemini API's free tier is the no-cost option. Using a subscription's browser
voice UI instead is a separate question (brain as an MCP connector, or
browser automation), not covered by this prototype yet.

## Fleet notes

- gpu-server-002: `llm-serve` (DeepResearch test) is paused for this work;
  `sudo systemctl start llm-serve` restores it. Voice services run as Docker
  containers with the NVIDIA CDI devices (`--device nvidia.com/gpu=0`).
- gpu-server-001 keeps serving `local-default` (llama.cpp :8080): 0.11 s to
  the first token over the LAN, the fastest responder measured; the
  `llm-api-proxy` on high-mem-server adds about a second.
- Hosts are reached as `<host>.local` on the LAN, else over NetBird.
