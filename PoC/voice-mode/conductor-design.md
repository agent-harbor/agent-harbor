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

## Turn end

The conductor decides when the user has finished (`conductor/turns.py`;
`conductor/README.md` "Turn end: gate or veto"). Silero VAD reports a pause
after its stop window of silence; Smart Turn v3, a small audio model on the
CPU, judges whether the turn so far sounds finished. Smart Turn always runs
on a worker thread, never on the event loop, and audio keeps flowing to the
talker while it runs. Two ways to combine them:

- **Gate**: the turn ends only when Smart Turn says "complete" (or after 3 s
  of silence). Its inference is on the reply's path.
- **Veto**: the turn ends at the VAD pause and the reply starts at once;
  Smart Turn's "not done" retracts that end. The talker's reply is cancelled
  (before any audio in practice: Smart Turn answers in tens of
  milliseconds, the talker's first audible audio comes 0.6 s or more after
  `response.create`; later, playback stops as at a barge-in), the turn
  re-opens, and the talker later answers the whole turn. Its inference is
  off the reply's path; each retraction costs one cancelled talker response.

## Screen context

What is on the user's screen reaches each part in the form it can use
(`conductor/screen.py`; `conductor/README.md` "Screen context";
`screen-context/README.md` for what each source costs):

- **When it is read**: at the start of each user turn (VAD speech start),
  so the turn can refer to what the user is looking at, and after a focus
  change (another app, window or title) once the focus has settled. One
  reading at a time; requests meanwhile coalesce into one more.
- **Talker**: a compact summary (app, window, file:line, selection, up to 40
  identifiers), at most 2000 tokens, as a mid-session `system` item. It is
  given only while the user is silent and the talker idle: never in the
  middle of a reply, and not during the user's turn, where the talker would
  prefill it after the user's audio, on the reply's path. A turn end that
  Smart Turn may still retract (veto) is part of the user's turn here, as
  for brain notes, since the verdict may re-open it. A reading that
  says what the last one said is not sent again.
- **Brain**: the whole reading (every identifier and the visible text) as a
  `screen` event with its next request; not again while the screen says the
  same, whatever triggered the reading. It gets the reading even when the
  talker's item cannot be built.
- **STT**: the on-screen identifiers as the transcription `prompt`, so
  spoken identifiers come back spelled as on screen.

## One protocol per capability

Every swappable part speaks an existing, widely implemented protocol, so
"where it runs" is a URL in the configuration.

| Part   | Protocol                                                             |
| ------ | -------------------------------------------------------------------- |
| Talker | OpenAI **Realtime** API over WebSocket (subset below)                |
| STT    | OpenAI `POST /v1/audio/transcriptions` (whole utterance)             |
| TTS    | OpenAI `POST /v1/audio/speech` (streamed PCM), for text-only talkers |
| LLM    | OpenAI `POST /v1/chat/completions` (streaming)                       |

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

| Part   | local (M1 Pro, MLX/MPS)               | gpu (gpu-server-002, 2× RTX 3090, Docker)                  | cloud                                  |
| ------ | ------------------------------------- | ---------------------------------------------------------- | -------------------------------------- |
| Talker | small speech-to-speech model (≤ 3 GB) | larger speech-to-speech model                              | OpenAI Realtime; Gemini Live (adapter) |
| STT    | mlx-whisper                           | faster-whisper large-v3 (OpenAI API)                       | OpenAI / Groq transcription            |
| TTS    | Kokoro / Pocket TTS                   | Kokoro (OpenAI API)                                        | OpenAI / ElevenLabs                    |
| Brain  | Claude Code session (`brain/`)        | (same; its fast LLM can be gpu-server-001 `local-default`) | (same)                                 |

Subscriptions do not grant API access (ChatGPT, Gemini and Claude plans are
separate from API billing). The cloud talker therefore needs an API key; the
Gemini API's free tier is the no-cost option. Using a subscription's browser
voice UI instead is a separate question (brain as an MCP connector, or
browser automation), not covered by this prototype yet.

## Fleet notes

- gpu-server-002: `llm-serve` (DeepResearch test) is paused for this work;
  `sudo systemctl start llm-serve` restores it. Voice services run as Docker
  containers with the NVIDIA CDI devices (`--device nvidia.com/gpu=0`).
- gpu-server-001 keeps serving `local-default` (llama.cpp :8080), the
  brain's `--responder gpu-server-001` preset: 0.088 s median to the first
  token from m4, the fastest responder measured (brain/README.md).
- The Agent Harbor hub and LLM proxy run on macbook-2012. The hub
  (`agent-harbor-hub.service`) serves REST and the web UI on
  `http://macbook-2012.home.arpa:39030` and QUIC on :4433. The fleet's LLM
  proxy (`llm-api-proxy.service`, OpenAI-compatible, no client key) is
  `http://macbook-2012.home.arpa:18081/v1`, balancing gpu-server-001
  :8080/:8000 and m3 :8080; it is the brain's `--responder llm-proxy` preset
  and adds about 0.17 s per turn. Agent Harbor's remote LLM proxy for
  subscription sessions (`llm-api-proxy serve-remote`, TLS) is
  `https://macbook-2012.home.arpa:18443`.
- Hosts are reached as `<host>.home.arpa`, else over NetBird. The `.local`
  (mDNS) names also resolve to a link-local IPv6 address first, which costs
  about 1 s per connection from Python (speech/README.md).
