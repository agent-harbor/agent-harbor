---
title: Voice Backend System
status: Draft
last_updated: 2026-11-30
---

<!-- cspell:words ASR VAD TTS WebRTC PipeWire WASAPI BlackHole Kokoro Parakeet Nemotron sherpa onnx lessac noloop -->

# Voice Backend System

_Hosts generalised to the hardware class and an example host: approved 2026-11-30 by ZK (inference-node q20)._

## Summary

Agent Harbor voice support should be built as a backend registry that can run,
compare, and swap multiple ASR, TTS, and full voice-dialogue backends. Local
backends remain the default for predictable automation, privacy, and tests. Web
interface backends are first-class because they can use the user's existing
subscriptions through Agent Harbor's browser automation stack.

The design separates three concerns:

1. **Audio processing**: microphone capture, normalization, VAD, ASR, domain
   correction, TTS, playback, and audio fixture generation.
2. **Conversation routing**: Manager Agent turns, task kickoff drafts, feedback
   answers, and web chat turns.
3. **Provider automation**: local model invocation, optional metered APIs, and
   user-controlled browser automation of services such as ChatGPT, Claude,
   Gemini, Grok, DeepSeek, Kimi, and similar services.

Browser automation must operate through an authenticated browser profile owned by
the user. It must not scrape credentials, ignore provider rate limits or terms,
or solve CAPTCHAs on its own; how far browser automation may go against bot
defenses, and when a CAPTCHA may go to a solver service, is decided once in
[Browser-Command.md BRW-AREQ3](Browser-Automation/Browser-Command.md#brw-areq3-look-like-one-consistent-person-captchas-go-to-a-granted-solver-or-to-the-person-each-site-has-a-mode-statusapproved).

## Goals

- Make ASR and TTS providers pluggable and measurable.
- Support local, browser-web, official API, and fixture backends behind the same
  orchestration layer.
- Provide the ASR, TTS and dialogue backends that voice input
  ([Voice Activation](Voice-Activation.md), [Voice Transcription](Voice-Transcription.md),
  [Voice Read-Back](Voice-Read-Back.md), [Voice Dictation Intents](Voice-Dictation-Intents.md))
  and prepared calls ([Voice Channel](Voice-Channel.md)) run on.
- Let users compare quality, latency, reliability, resource use, and cost in
  practice using the same prompt/audio corpus.
- Reuse Agent Harbor's existing chat-service browser adapters instead of creating
  a parallel provider stack.
- Keep the Tier-1 resident daemon small when voice is idle. Heavy models, browser
  sessions, and virtual audio plumbing are loaded only when explicitly used.

## Non-Goals

- No credential extraction from provider sites.
- No hidden provider-internal API replay unless the provider documents it as
  supported for the user's plan.
- No CAPTCHA solving: the voice backend reports a bot challenge or CAPTCHA
  (`challenge`) and never answers or clicks it. Its browser is an ordinary
  end-user browser with the automation tells removed, as the browser
  automation layer's BRW-AREQ3 and "The browser is an ordinary end-user
  browser" below say; it has no bot-defence handling beyond that. No
  unattended bulk traffic generation.
- No requirement that every provider expose all three layers. Some providers are
  ASR-only, TTS-only, text-chat-only, or full voice-dialogue-only.

## Backend Families

### Local ASR Backends

Local ASR backends accept audio and return transcript data. They are the best fit
for deterministic tests, hold-to-talk, and privacy-sensitive task kickoff.

Initial candidates:

- `whisper-cpp`: robust fallback, multilingual, quantized CPU/GPU support.
- `nemotron-streaming`: low-latency English streaming ASR candidate.
- `parakeet-tdt`: high-quality NVIDIA ASR candidate where licensing and runtime
  support are acceptable.
- `qwen3-asr`: multilingual streaming/offline candidate.
- `fixture-asr`: deterministic test backend that maps fixture audio IDs to known
  transcripts.

### Local TTS Backends

Local TTS backends accept text and return audio.

Initial candidates:

- `piper`: deterministic, small, offline baseline.
- `kokoro`: higher-quality lightweight local TTS candidate.
- `system-tts`: OS speech synthesis where available.
- `fixture-tts`: deterministic test backend that emits stable WAV fixtures.

Kokoro voices belong to a model release. A Kokoro model selects its voice by
speaker ID, and the sherpa-onnx Kokoro releases number their speakers
differently: v1.0 has 54 speakers, with `af_heart` as speaker 3; v1.1 has 103,
has no `af_heart`, and its speaker 3 is the Chinese voice `zf_001`. The
`kokoro` backend resolves a voice name through the speaker table of the
release that its `model` directory names
(`crates/ah-voice/src/kokoro_speakers.rs`, copied from each model's
`speaker_names` metadata). A directory that names no known release resolves
against the v1.0 table. An explicit `speaker_id` overrides the name. The
shipped profile (`configs/voice/local-models.toml`) uses the v1.1 int8 model
with `af_maple`, speaker 0. Its `voice` and `speaker_id` name the same speaker
of that release, and `crates/ah-voice/tests/kokoro_speaker_map.rs` holds them
to its table (`docs/Voice-Local-Models.md` § Kokoro Voices).

### Browser Text Chat Backends

This is the lowest-risk way to use web subscriptions:

1. Agent Harbor records audio locally.
2. Local ASR transcribes it.
3. Domain correction produces the Manager-facing text.
4. Browser automation submits that text to a selected web chat service.
5. The adapter extracts the text response.
6. Agent Harbor performs local TTS playback if voice output is enabled.

This path uses the provider's web reasoning, deep research, search, and chat
subscription features while keeping ASR/TTS local and testable.

### Browser Voice Dialogue Backends

Browser voice dialogue backends use a provider's web voice experience directly.
They are a compound backend because ASR, LLM turn-taking, and TTS may all happen
inside the provider's web UI.

Agent Harbor should model them as `DialogueBackend`, not as separate ASR/TTS
providers. The adapter may expose transcripts and audio events when the web UI
makes them visible, but those are optional capabilities discovered at runtime.

Possible transport modes:

- **User microphone mode**: the browser uses the real microphone. Agent Harbor
  orchestrates session start/stop and reads DOM-visible transcripts/responses.
- **Virtual microphone mode**: Agent Harbor feeds a WAV/PCM stream into a virtual
  microphone device. This is required for automated comparisons.
- **Browser-native upload mode**: if a service supports attaching an audio file,
  Agent Harbor uploads the file and extracts the response as a text-chat turn.
- **Output capture mode**: Agent Harbor captures browser tab/system audio through
  a virtual sink or OS loopback for analysis and optional recording.

Browser voice backends are expected to be less stable than local backends because
provider UIs change. They should be opt-in and health-checked before each use.

A browser voice dialogue is a live responder for prepared calls only. In the prototypes a note was
typed into the provider's page at about 15 ms a character (Grok, 2026-11-19), so a call brief
cannot be given to a browser talker by typing (a 4000-token brief, roughly 16,000 characters,
would take about four minutes; derived). Whether a brief can be pasted or attached is probed per
service before a browser talker is offered for calls.

### Official API Backends

Official ASR, TTS, and realtime APIs may be supported as another backend family.
They are useful as baselines and for teams that prefer contractual APIs, but they
are not the primary design assumption.

Measured in the voice prototypes (VMP-M8, 2026-11-16, on the operator's
desktop under its everyday load): Gemini Live
(`gemini-2.5-flash-native-audio-preview-09-2025`, free tier) as the live
responder answered 12 of 12 turns, with a median of 2.28 s from the end of
speech to the first audible reply (p90 3.68 s), against 1.45 s for the
self-hosted speech-to-speech talker on the same desktop. Almost all of it is
the model's own wait before its first content (1.22-1.41 s). Gemini Live
answers only the last part of a turn the client split at a pause, so a
client must not wait for replies to the earlier parts. OpenAI Realtime has
not been measured.

_From the voice prototypes' findings (SP6 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

### Self-Hosted Server Backends

<!-- provenance: developer -->

Approved by ZK, 2026-11-27 (inference-node question 2, §5.2).

These backends reach a speech server over the network by URL: an Agent Harbor
inference node ([Inference-Node.md](Inference-Node.md)), Speaches, LocalAI or
any other server that speaks the protocol.

- `openai-audio-http`: an ASR backend (`POST /v1/audio/transcriptions`) or a TTS
  backend (`POST /v1/audio/speech`) on an OpenAI-compatible audio endpoint.
- `realtime-ws`: a dialogue backend that speaks the talker's Realtime-subset
  WebSocket protocol ([Voice-Channel.md → Realtime-Subset Talker Protocol](Voice-Channel.md#realtime-subset-talker-protocol)).

Their capability data (languages, streaming, voices, sample rates, the
talker's context) comes from configuration. When the server publishes the
inference node's manifest (`GET /v1/node`), discovery fills in only the fields
that configuration leaves unset, and configuration wins on a conflict
([Inference-Node.md](Inference-Node.md) IN-AREQ4 and IN-AREQ5). A server
without that manifest is configured fully by hand. Their health is the
server's `/health`.

## Web Interface Grounding

The browser backend design is grounded in two evidence streams:

1. The existing Agent Harbor chat-service adapter work under
   `electron-app/src/main/browser-automation/adapters`, which already documents
   service URLs, selectors, auth probes, feature toggles, model selection,
   message extraction, and live-test scaffolding for ChatGPT, Claude, Gemini,
   Grok, DeepSeek, Kimi, and adjacent services.
2. Public provider documentation for current consumer web/mobile voice surfaces.

This is not the same as claiming every browser voice mode is production-ready.
Provider web UIs change frequently, and voice surfaces often expose fewer stable
DOM hooks than text chat. Each browser voice backend must therefore pass a live
capability probe against the user's authenticated profile before it can be used
for an automated audio call or benchmark.

| Service  | Current grounding                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Backend stance                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ChatGPT  | Public OpenAI help documents desktop-web voice at `chatgpt.com`, browser microphone permission, voice selection, in-chat/separate voice modes, limits, and transcript availability after the conversation. The existing adapter docs already cover text chat, model/mode selectors, file upload, deep research, and `VoiceInput`. Observed 2026-11-03 (VMP-M7), before the end-user posture (2026-11-16): `chatgpt.com` served a bot-challenge page to a headless Chromium that did not hide automation, and sent a headed one to `/auth/login` with the session store `ah ask`'s engine uses. Observed 2026-11-17 (VMP-M7) in the installed Google Chrome in the end-user posture: signed in, no challenge; voice mode starts from "Start Voice" and ends with "End Voice"; the page shows no transcript during voice mode; 9 of 9 spoken turns answered, first audible reply 1.58-2.96 s (median per utterance, on the operator's desktop under its everyday load). A message typed during voice mode is accepted (checked again 2026-11-17 on the same desktop): voice mode shows a "Type" text box, with a hidden copy of it ahead of the shown one, and a question typed into it after the spoken reply was answered aloud with voice mode kept on. The page shows no transcript during voice mode, so whether the typed message joined the conversation, and what the answer said, cannot be read from the page. | `browser-text-chat` is high priority. `browser-voice-dialogue` is feasible but must validate voice-mode selectors, transcript timing, permission prompts, and virtual microphone behavior live, in the end-user posture (a bot challenge is reported, never answered or clicked).                                                                                                                                                                                                                       |
| Gemini   | Google help documents Gemini Live in Chrome on desktop, including microphone/speaker permissions, "Go Live", interruptions, captions, and switching to text mode. On a computer, Live is started from Chrome's own "Ask Gemini" control at the top of the browser (browser UI, not the `gemini.google.com` page). The existing Gemini adapter docs cover text chat, file upload, model/mode controls, deep research, and microphone selector assumptions. Observed 2026-11-17 (VMP-M7) on a signed-in `gemini.google.com` in the installed Google Chrome, in the end-user posture: the page offers no Live or voice-conversation control, only "Dictate" (dictation into the text box).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `browser-text-chat` is high priority. `browser-voice-dialogue` should target Gemini in Chrome first; it is distinct from ordinary `gemini.google.com` automation, and page-level automation cannot reach browser UI. Probed live on 2026-11-17, the signed-in web app offers no Live control, so `browser-voice-dialogue` is not available on `gemini.google.com`; Gemini Live is reached through the official API backend ([Official API Backends](#official-api-backends)).                           |
| Grok     | xAI/X public docs describe Grok on web/mobile/X, voice input, Grok.com as the full-featured web assistant, and subscription linkage. The existing Grok adapter docs include a voice-mode button selector. Observed on a signed-in grok.com (2026-11-03, VMP-M7): "Enter voice mode" starts a spoken conversation in the page, both sides appear as chat messages, and a message typed into voice mode's text box joins the same conversation and is answered aloud and in text while voice stays on.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `browser-text-chat` is high priority. `browser-voice-dialogue` works on grok.com through the fake microphone and the in-page output tap, in the end-user posture (installed Google Chrome, offscreen window; 2026-11-17: 9 of 9 turns, first audible reply 1.08-1.64 s median per utterance, on the operator's desktop under its everyday load), and a message typed during voice mode joins the conversation (verified 2026-11-03, 2026-11-15 and 2026-11-17); usage-limit UI remains to be validated. |
| Claude   | Anthropic public docs currently ground voice mode on mobile apps. The existing Claude web adapter docs remain relevant for text chat, artifacts, model/mode handling, and web-backed reasoning.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Treat Claude as `browser-text-chat` for now. Do not claim `browser-voice-dialogue` until desktop-web voice or a supported mobile automation target is confirmed.                                                                                                                                                                                                                                                                                                                                        |
| Kimi     | Official Kimi help grounds web chat, web search, thinking mode, agent mode, multimodal/file workflows, and mentions voice calls at a product level. The current evidence is not specific enough to mark desktop-web voice automation ready.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Treat as `browser-text-chat` first. Add a capability probe for voice controls before enabling `browser-voice-dialogue`.                                                                                                                                                                                                                                                                                                                                                                                 |
| DeepSeek | Existing adapter/docs and public product materials ground text chat. No reliable current public evidence in this pass confirms a native desktop-web voice conversation mode.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Treat as `browser-text-chat` only; use local ASR/TTS around the web chat when voice entry/output is desired.                                                                                                                                                                                                                                                                                                                                                                                            |

_The ChatGPT, Grok and Gemini observations of 2026-11-17: from the voice prototypes' findings (SP7 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

_The ChatGPT typed-message observation was updated on 2026-11-17 from the second check (plan VMP-M7, VMP-M11 Spec Changes); the first check had looked only at the hidden copy of the text box. A factual update: no requirement changed._

The implementation must store this distinction as capability data, not as static
assumptions. A user may have a different feature set because of geography, plan,
rollout cohort, browser, workspace policy, or provider UI experiments.

## Local Backend Guarantee

Local backends remain fully supported and are not secondary to browser providers.
They are the required baseline for:

- hold-to-talk task kickoff,
- always-on leader phrase detection,
- automated tests,
- privacy-sensitive use,
- offline/degraded operation,
- benchmarking web providers against a stable control,
- avoiding metered API costs when the user does not want them.

Browser-backed services are dialogue providers and reasoning providers; they do
not replace the local ASR/TTS pipeline. Even when a browser voice dialogue is
enabled, Agent Harbor should keep local ASR/TTS available for fallback,
transcript verification, regression tests, and accessibility modes.

Voice input runs on ASR, correction and TTS alone, so the local backends carry it end to end.

A local speech-to-speech live responder has not been measured. The voice
prototypes have one (LFM2.5-Audio-1.5B on MLX). Its one latency run on the
operator's desktop was stopped after the first turn, because loading the
model left the desktop short of memory and macOS grew its swap. Before a
local live responder is offered for calls, its time from the end of speech to the
first audible reply is measured as the self-hosted and cloud paths were, on
a host that can hold the model.

_From the voice prototypes' findings (SP9 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

The detailed local backend implementation plan is tracked in
[Voice Local Backends Milestones](../milestones/Voice-Local-Backends.milestones.md).

## Core Traits

The Rust library should expose provider traits that are independent of CLI, REST,
Slint, WebUI, and Electron callers.

```rust
pub trait AsrBackend: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> AsrCapabilities;
    async fn transcribe(&self, input: AudioInput, options: AsrOptions)
        -> Result<AsrResult>;
}

pub trait StreamingAsrBackend: AsrBackend {
    async fn start_stream(&self, options: AsrStreamOptions)
        -> Result<Box<dyn AsrStream>>;
}

pub trait TtsBackend: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> TtsCapabilities;
    async fn synthesize(&self, text: &str, options: TtsOptions)
        -> Result<AudioOutput>;
}

pub trait DialogueBackend: Send + Sync {
    fn id(&self) -> &str;
    fn capabilities(&self) -> DialogueCapabilities;
    async fn open_session(&self, options: DialogueSessionOptions)
        -> Result<Box<dyn DialogueSession>>;
}
```

`DialogueBackend` covers local Manager Agent calls, browser text chat, browser
voice dialogue, and optional realtime APIs. It should emit a unified event stream:

```rust
pub enum DialogueEvent {
    SessionStarted { backend_id: String },
    UserTranscriptDelta { text: String },
    UserTranscriptFinal { text: String, confidence: Option<f32> },
    AssistantTextDelta { text: String },
    AssistantTextFinal { text: String },
    AssistantAudioStarted,
    AssistantAudioDelta { pcm16: Vec<u8>, sample_rate_hz: u32 },
    AssistantAudioEnded { audio_ref: Option<AudioArtifactRef> },
    ToolCallRequested { tool_name: String, arguments: serde_json::Value },
    PermissionRequired { reason: String },
    UsageLimitObserved { message: String, reset_hint: Option<String> },
    BackendDegraded { reason: String },
    SessionEnded,
}
```

_Approved 2026-12-07 by ZK (inference-node IN2 dialogue): the `AssistantAudioDelta` variant above, this paragraph, the next one and the `DialogueSession` block._

`AssistantAudioDelta` carries one chunk of the assistant's speech as mono PCM16, for a backend that streams audio to the caller (`realtime-ws`). A backend that plays its audio itself, such as a browser voice dialogue, reports only `AssistantAudioStarted` and `AssistantAudioEnded`.

A `DialogueSession` takes the user's turn and yields the events. The caller interleaves the two: it sends a turn, then reads events until the response is done.

```rust
pub trait DialogueSession: Send {
    async fn push_audio(&mut self, pcm16: &[u8]) -> Result<()>;   // the user's speech
    async fn commit_audio(&mut self) -> Result<()>;               // ends the spoken turn, asks for a response
    async fn send_text(&mut self, text: &str) -> Result<()>;      // a typed turn, then a response
    async fn cancel_response(&mut self) -> Result<()>;            // barge-in
    async fn next_event(&mut self) -> Result<Option<DialogueEvent>>;
    async fn close(&mut self) -> Result<()>;
}
```

_Moved here from [Voice Channel](Voice-Channel.md) on 2026-11-21 (approved 2026-11-21 by ZK): Text-to-Speech with its content adaptation, and the crate architecture._

## Text-to-Speech (TTS)

For voice output, the system synthesizes agent responses into speech:

```typescript
interface TTSProvider {
  /** Synthesize text to audio. */
  synthesize(text: string, options?: TTSOptions): Promise<AudioBuffer>;

  /** Available voices. */
  voices(): Promise<Voice[]>;
}

interface TTSOptions {
  voice?: string;
  speed?: number; // 0.5–2.0, default 1.0
  format?: 'wav' | 'mp3' | 'opus';
}
```

### TTS Content Adaptation

Agent responses often contain code, tables, and technical content that does not read well as speech. The TTS pipeline includes a content adapter:

- Code blocks → "Here's a code example. I'll skip reading the code, but it shows how to configure the heartbeat policy."
- Tables → Summarized as bullet points.
- URLs → "Link to the ACP spec" (not the raw URL).
- Technical identifiers → Spelled out or phonetically pronounced based on vocabulary.

## Crate Architecture

Audio processing is isolated in a dedicated crate so the same pipeline can be embedded in the desktop hold-to-talk, the WebUI, the Electron app, and any other communication channel that receives voice streams. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### `ah-voice` — Shared Audio Processing Library

A Rust library crate that owns all audio concerns: recording, transcription, domain correction, TTS, and VAD. It exposes abstract traits for the ASR/TTS backends and a concrete pipeline that wires them together.

| Responsibility                | Details                                                                                                                            |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `TranscriptionProvider` trait | Whisper local (ONNX), OpenAI, Deepgram, Google Cloud STT                                                                           |
| `TTSProvider` trait           | System TTS, OpenAI, ElevenLabs                                                                                                     |
| `DomainErrorCorrector`        | Vocabulary matching (Levenshtein, Soundex/Metaphone), context disambiguation, compound term recognition                            |
| Voice Activity Detection      | Silero VAD via ONNX Runtime                                                                                                        |
| Audio I/O                     | Record from mic (cpal), play audio, encode/decode (wav, opus)                                                                      |
| Capture interface             | The one microphone capture interface every surface implements ([Voice Activation](Voice-Activation.md#desktop-global-audio-entry)) |
| Domain dictionary builder     | Consumes vocabulary from `semantic-search` crate                                                                                   |
| Content adapter               | Transforms agent responses for speech (skip code blocks, summarize tables)                                                         |

```rust
// crates/ah-voice/src/lib.rs

pub trait TranscriptionProvider: Send + Sync {
    fn transcribe(&self, audio: &AudioBuffer, options: &TranscriptionOptions)
        -> Result<TranscriptionResult>;
    fn is_available(&self) -> Result<bool>;
}

pub trait TTSProvider: Send + Sync {
    fn synthesize(&self, text: &str, options: &TTSOptions) -> Result<AudioBuffer>;
    fn voices(&self) -> Result<Vec<Voice>>;
}

/// The full voice processing pipeline.
pub struct VoicePipeline {
    transcriber: Box<dyn TranscriptionProvider>,
    corrector: DomainErrorCorrector,
    tts: Box<dyn TTSProvider>,
    vad: VoiceActivityDetector,
}

impl VoicePipeline {
    /// Transcribe audio and apply domain correction.
    pub fn process_audio(&self, audio: &AudioBuffer) -> Result<CorrectedTranscript>;

    /// Synthesize text to speech with content adaptation.
    pub fn speak(&self, text: &str) -> Result<AudioBuffer>;

    /// Update the domain dictionary from an updated vocabulary.
    pub fn rebuild_dictionary(&mut self, vocabulary: &[VocabularyTerm]) -> Result<()>;
}
```

Dependencies: `cpal` (audio I/O), `ort` (ONNX Runtime for Whisper/VAD), `rusqlite` (only indirectly via `semantic-search` vocabulary). No Agent Harbor domain types — the crate is reusable beyond AH, though the domain correction feature naturally benefits from AH's vocabulary.

### Integration Points

| Consumer               | How it uses `ah-voice`                                                         |
| ---------------------- | ------------------------------------------------------------------------------ |
| `ah-cli`               | `ah voice` subcommands: `start`, `memo`, `transcribe`, `correct`               |
| WebUI (Electron)       | Voice button calls `ah-voice` via N-API native addon or subprocess             |
| `ah-core`              | Wires `ah-voice`'s `DomainErrorCorrector` to `ah-doc-index` vocabulary updates |
| Communication channels | Any channel receiving voice streams delegates to `ah-voice` for transcription  |

_The capture-interface row, `ah-voice` in place of the folded `ah-audio`, and no `ah-tui` voice
input: approved 2026-12-07 by ZK (VUC milestones-to-specs)._

The voice-input specs that use the pipeline: [Voice Activation](Voice-Activation.md),
[Voice Transcription](Voice-Transcription.md), [Voice Read-Back](Voice-Read-Back.md) and
[Voice Dictation Intents](Voice-Dictation-Intents.md); calls: [Voice Channel](Voice-Channel.md).

## Browser Adapter Extension

The existing Electron chat-service adapter layer already models provider
features, prompt submission, response streaming, chat history, model selection,
web search, extended thinking, and deep research. Voice support should extend
that adapter surface instead of creating unrelated service adapters.

Add these feature flags:

```typescript
export enum ChatFeature {
  VoiceInput = 'voice_input',
  VoiceConversation = 'voice_conversation',
  VoiceTranscriptExtraction = 'voice_transcript_extraction',
  BrowserAudioOutputCapture = 'browser_audio_output_capture',
  AudioFileUpload = 'audio_file_upload',
}
```

Add an optional interface implemented only by services where the web UI supports
voice:

```typescript
export interface WebVoiceSessionAdapter extends ChatCapabilities {
  startVoiceSession(frame: Frame, options?: WebVoiceSessionOptions): Promise<WebVoiceSession>;
}

export interface WebVoiceSession {
  events(): AsyncGenerator<WebVoiceEvent, void, unknown>;
  sendAudio?(audio: AudioChunk): Promise<void>;
  endUserTurn?(): Promise<void>;
  interrupt?(): Promise<void>;
  stop(): Promise<void>;
}
```

The adapter must report capabilities at runtime. For example, a service may
support browser voice conversation but not expose assistant transcripts in the
DOM, or it may expose transcripts only after the turn is finished.

## Virtual Audio Strategy

Automated comparison of browser voice sessions requires virtual audio devices.

Linux first:

- Use PipeWire virtual sources/sinks where available.
- Feed test audio into the browser through a virtual microphone.
- Capture provider speech from a dedicated browser sink monitor.
- Keep this outside the Tier-1 baseline; spin it up only for a voice session or
  benchmark.

Later platform work:

- macOS: BlackHole or native CoreAudio aggregate devices.
- Windows: WASAPI loopback for output capture and a virtual cable driver for
  input injection when needed.

Manual user-microphone mode remains available without virtual devices, but it is
not suitable for automated scoring.

### macOS Prototype: Fake Capture Device and In-Page Output Tap

The macOS prototype (Voice Mode Prototypes plan, VMP-M7;
`electron-app/src/main/browser-automation/voice/`) needs no virtual CoreAudio
device on either side:

- **Input.** Chromium's own fake capture device is the virtual microphone:
  the browser starts with `--use-fake-ui-for-media-stream`,
  `--use-fake-device-for-media-stream` and
  `--use-file-for-fake-audio-capture=<wav>%noloop`, so the page's
  `getUserMedia()` gets a device labelled "Fake Default Audio Input" that plays
  the WAV once, in real time, from the moment the page opens it. The file is
  fixed per browser launch, so an automated run is one launch per utterance;
  the profile carries the login between launches.
- **Output.** Instead of a virtual sink, a script added to the browser context
  before any page script records what the page renders: Web Audio nodes
  connected to the destination, playing media elements (including a WebRTC
  remote stream in an `<audio srcObject>`), and the microphone stream the page
  received, each with wall-clock timestamps. It observes only audio the page
  plays and the microphone it opens; it reads no cookies, storage or network
  traffic. A muted element is not recorded (the user would not hear it).
- **Nothing reaches the host's audio hardware.** The browser also runs with
  `--mute-audio` and `--disable-audio-output` (the output device replaced by a
  fake one; Web Audio and media elements still render). Every run checks, per
  process through CoreAudio's process objects (macOS 14.2+), that no process
  of the browser ran input or output IO, and that the microphone label is the
  fake device's. `--mute-audio` alone is not enough: a muted Chromium still
  runs output IO on the speakers (observed on an Apple-silicon Mac).
- **The browser is an ordinary end-user browser** (decided 2026-11-16 by
  ZK). A provider run's browser is indistinguishable from a
  regular end-user browser, so a provider has no basis to block it. For every
  provider run (a voice turn, the page probe, the bench), the backend's
  `end-user` posture (`voice-browser.ts`):
  - runs a real Chromium-family build: Playwright's full Chromium by
    default, the installed Google Chrome with the driver's `--chrome` (the
    install locations Playwright's `channel: 'chrome'` uses), or a given
    executable; never `chromium-headless-shell`, which is refused. The app's
    Electron, as `ah ask` uses it, would satisfy this policy too; the
    prototype does not run one, because the fake capture file is a command-line
    switch of each launch;
  - runs it headed, in an offscreen window by default: the window is asked
    for far off the screen and is minimized through CDP
    (`Browser.setWindowBounds`) before any page is opened, so no page shows
    on the operator's screen. On macOS the position is not honoured (measured
    on an Apple-silicon Mac: the first window opens on the screen, and a window moved off it is
    clamped to the edge with 40 px showing), so there the empty window shows
    for the moment between the browser's start and the minimize. `--headed`
    keeps the window visible. A headed window rather than headless, because
    headless Chromium has tells of its own (`HeadlessChrome` in the user
    agent, `navigator.webdriver` true);
  - launches without Playwright's `--enable-automation` and with
    `--disable-blink-features=AutomationControlled`, so `navigator.webdriver`
    is false, with no user-agent override (the headed build's own user agent
    is the end-user one) and never a remote-debugging port (Playwright
    drives it over its pipe);
  - runs without Chromium's sandbox (Playwright's `--no-sandbox`). This is a
    security trade-off: provider pages render in unsandboxed renderer
    processes running as the operator, with the copied session store in
    reach of a renderer exploit. It is accepted for now because the fake
    microphone reads nothing from its file when the sandbox is on (measured
    on an Apple-silicon Mac: the page's microphone stayed silent), and `ah ask`'s real-Chromium
    launch already runs this way. A fix that keeps the renderer sandbox and
    the fake microphone is wanted
    (`issues/2026-11-16-the-voice-browser-runs-provider-pages-without-chromiums-sandbox-because-its-fake-microphone-reads-nothing-inside-it.org`).
    The switch is not visible to page scripts;
  - applies the automation-tell removal `ah ask` applies, from the same code
    (`electron-app/src/main/real-chromium.ts`): its stealth init script
    (`navigator.webdriver` false, a plausible WebGL renderer,
    `window.chrome.runtime`, de-duplicated `navigator.languages`) and, for
    the offscreen window, its Page Visibility override (`document.visibilityState`
    `visible`, `hidden` false), for parity with `ah ask`'s offscreen windows.
    On macOS a minimized page reads `visible` even without the override, because
    Playwright's default switches (`--disable-backgrounding-occluded-windows`,
    `--disable-renderer-backgrounding`) keep it from being backgrounded; the
    override is what holds where they do not;
  - keeps `--password-store=basic` and `--use-mock-keychain`, so no Keychain
    prompt is raised.

  The tests assert this on an end-user browser against the local test page
  and stand-in pages served by Playwright's router (never a provider site):
  the browser process's command line, read from the process table, has no
  `--enable-automation` and has `AutomationControlled` disabled, and the
  page sees `navigator.webdriver === false`, `window.chrome.runtime`, and,
  in its minimized window, `document.visibilityState === 'visible'` from the
  override (an own property of `document`, not the native accessor on
  `Document.prototype`). The local
  voice-mode test page keeps Playwright's defaults (`playwright-defaults`:
  the headless shell, `--enable-automation`), which keeps its functional tests
  and the bench's functional run as they were measured; nothing judges the
  browser there, and the same checks show `navigator.webdriver === true`
  there, their negative control. One end-to-end turn on the local page runs
  the end-user posture too. A page that answers with a bot-challenge
  interstitial is reported as `challenge` and never answered or clicked.

- **Profile and login.** A provider run uses the user's managed Agent Browser
  Profile, the same one `ah ask --browser-profile <name>` (and the ask
  configuration's `browser_profile`) uses, resolved as the product resolves
  it (`specs/Agent-Browsers/Agent-Browser-Profiles.md`: the profiles base
  directory, the profile-name grammar, the Chromium data in
  `<profile>/browsers/chromium`; the service counts as available when the
  profile's metadata has a login expectation or authenticated origin for it).
  The session store is the one `ah ask`'s automation engine uses:
  `<profile>/browsers/chromium` itself, the Electron session store that the
  status check, the session import and the vault restore write, unless only
  its `Default/` profile has cookies (the engine's rule, shared as
  `managed-session-store.ts`). The run's Chromium gets a temporary user data
  directory whose `Default/` profile is a copy of that store; pointing
  Chromium at `<profile>/browsers/chromium` would read `Default/` instead,
  which on one Mac on 2026-11-03 held a ChatGPT session two weeks older than the
  engine's. The run never writes to the managed profile: the store is chosen
  from row counts taken on copies of its cookie databases, and the browser
  runs on the copy. Before voice mode is started the page's login is checked
  with the service adapter's own `verifyLogin`, read-only: it clicks nothing
  and does not navigate through a sign-in flow (unlike `ah ask`'s check,
  which accepts Grok's terms-update gate and Google's consent modal and tries
  Google's passive sign-in). A page held by a gate is reported by the gate:
  `challenge` (a bot-challenge interstitial, waited out up to the check's
  bound but never answered), `terms_gate` (Grok's terms update), or
  `consent_required` (Google's consent page or modal). On anything but
  "authenticated" the run ends with that result (`not_authenticated` for a
  signed-out or undecided page), and no control is clicked, so no login form
  is ever filled, no terms or consent are given and no interactive login is
  opened. The page probe's click (`--probe-click`) is refused on the same
  conditions. Acquiring or
  restoring a session stays with the product's own path (`ah ask`'s login
  acquisition: status check, best-effort session import, then an interactive
  login unless `--non-interactive`; vault sync with `ah credentials pull`);
  the voice backend names it in its `not_authenticated` message and does not
  repeat it.
- **Overlays.** Before clicking the voice control the backend clicks away the
  overlays a user would dismiss because they cover the page (a cookie
  notice's "Reject All", a promotional prompt's "No, thank you"), listed per
  service with its controls. It never answers a login, terms-acceptance,
  consent or challenge control: a listed overlay whose selector or label has
  such wording (log in, sign in or up, terms, accept, agree, consent, verify,
  challenge, "Got it") is not clicked, and a test checks every service's list
  against that wording.

The Linux PipeWire path above remains the production target; this mode is
for automated comparison on macOS and for tests against a local voice-mode
test page.

Dictating a task is specified in
[Voice Dictation Intents → Spoken Task Specification Flow](Voice-Dictation-Intents.md#spoken-task-specification-flow);
it uses the `DialogueBackend` registry above only when a dictation is structured.

## Benchmark Harness

Add a benchmark/experiment runner:

```sh
ah voice bench \
  --suite specs/fixtures/voice/manager-kickoff.yaml \
  --backends whisper-cpp,nemotron-streaming,piper,kokoro,chatgpt-web,gemini-web \
  --out artifacts/voice-bench/2026-05-18
```

The suite should contain:

- Audio files or TTS-generated prompts.
- Expected transcripts.
- Domain vocabulary terms.
- Expected wake/leader phrase behavior.
- Expected task-draft fields.
- Expected read-back text, intents and anchors.
- Optional human scoring prompts for conversational quality.

Metrics:

- ASR word error rate and character error rate.
- Domain term recovery rate before and after correction.
- Wake phrase false accept / false reject rate.
- End-of-utterance latency: from the true end of speech (known exactly for
  file input) to the turn end the reply follows.
- From the true end of speech to the first audible reply (the first 20 ms
  window above a fixed level), and to the thinking assistant's finding being
  audible. Both are measured per run, and reports give medians with their
  spread.
- First-token and final-response latency.
- TTS real-time factor, voice quality score, and intelligibility score.
- Browser adapter reliability: login status, selector health, timeout rate,
  transcript extraction success, audio capture success.
- Resource impact: RSS, CPU, threads, file descriptors, GPU use when available.
- Cost mode: local, web subscription, or metered API.
- The call brief's effect: from the end of speech to the first audible reply and to the answer
  spoken, with and without the brief; the share of questions the brief answers; the
  invented-fact rate.

Transcription, read-back and intent metrics are defined in their own specs and run on this
harness.

Reports should be machine-readable JSON plus a compact Markdown summary.

Every latency report records the load of each host on the path before and
after every run, and says under which condition it was taken (an idle host,
a stated everyday load, or diagnostic). Figures taken under different
conditions are not compared without saying so.

_The two latency measures and the host conditions: from the voice prototypes' findings (SP8 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

## Test Strategy

- Unit-test backend contracts with `fixture-asr` and `fixture-tts`.
- Add real audio fixture tests that use generated spoken phrases, not only sine
  waves. These can be checked in as small WAV files or generated deterministically
  from `fixture-tts`.
- Keep live web provider tests opt-in because they require logged-in browser
  profiles and provider UI stability.
- Require mocked Playwright provider pages for CI adapter tests.
- For browser voice, require a Linux PipeWire virtual-audio integration test
  before marking the path production-ready on Linux.
- Do not accept ignored or assertion-weak tests as milestone evidence.

## Configuration Shape

```toml
[voice]
enabled = true

[voice.pipeline]
default_asr = "whisper-cpp"
default_tts = "piper"
default_dialogue = "local-manager"

[[voice.backends.asr]]
id = "whisper-cpp"
kind = "local"
model = "large-v3-turbo-q5"

[[voice.backends.asr]]
id = "nemotron-streaming"
kind = "local"
runtime = "sherpa-onnx"

[[voice.backends.tts]]
id = "piper"
kind = "local"
voice = "en_US-lessac-medium"

[[voice.backends.tts]]
id = "kokoro"
kind = "local"
voice = "af_heart"

[[voice.backends.dialogue]]
id = "chatgpt-web"
kind = "browser-text-chat"
service = "chatgpt"
browser_profile = "chatgpt"

[[voice.backends.dialogue]]
id = "gemini-web-voice"
kind = "browser-voice-dialogue"
service = "gemini"
browser_profile = "gemini"
virtual_audio = "pipewire"

[[voice.backends.asr]]
id = "gpu-stt"
kind = "openai-audio-http"
url = "http://inference-node.example:8771"   # a node's STT port
api_key_file = "~/.config/agent-harbor/inference-node-key"
model = "deepdml/faster-whisper-large-v3-turbo-ct2"
languages = ["en", "bg"]          # optional; discovery fills what is unset

[[voice.backends.tts]]
id = "gpu-tts"
kind = "openai-audio-http"
url = "http://inference-node.example:8772"   # a node's TTS port
voice = "af_heart"

[[voice.backends.dialogue]]
id = "gpu-talker"
kind = "realtime-ws"
url = "ws://inference-node.example:8770/v1/realtime"
context_tokens = 4000

[voice.tts]
provider = "system"            # "system" | "openai" | "elevenlabs"
voice = "default"
speed = 1.0
```

The `openai-audio-http` and `realtime-ws` kinds take `url` and a bearer key from
`api_key_env` (an environment variable) or `api_key_file` (a file), the same two
sources `[[llm-provider]]` offers ([Configuration.md](Configuration.md)), in this
file's snake_case. They also take, optionally, the inference node's manifest fields
that apply: `languages` (ASR), `voice_names` (TTS; `voices` is already the sherpa
backends' voices file), `sample_rate_hz` and `context_tokens` (dialogue). A field set
here overrides discovery.

`[voice.transcription]` and `[voice.correction]` are in Voice-Transcription.md; `[voice.readback]`
in Voice-Read-Back.md.

## Implementation Milestones

1. **Provider contracts**: define ASR, streaming ASR, TTS, and dialogue backend
   traits plus capability structs and event types.
2. **Fixture backends**: add deterministic ASR/TTS fixtures and contract tests.
3. **Benchmark harness**: implement `ah voice bench` with JSON/Markdown reports.
4. **Local baseline**: wire `whisper-cpp`, `piper`, and existing domain
   correction through the new registry.
5. **Higher-quality local candidates**: add `kokoro` and one streaming ASR
   candidate behind optional feature/runtime checks.
6. **Browser text chat dialogue**: wrap existing chat-service adapters as
   `DialogueBackend` implementations.
7. **Browser voice dialogue, Linux**: add PipeWire virtual audio input/output and
   adapter capability probes.
8. **Spoken task specification**: see Voice-Dictation-Intents.md.
9. **UI integration**: expose backend selection, health (including a self-hosted
   server's `/health`), benchmark reports, and active voice-session state in Slint/WebUI.
10. **Voice-input specs**: Voice-Activation, Voice-Transcription, Voice-Read-Back and
    Voice-Dictation-Intents, each with its own milestones in the Voice Use Cases plan.

## Acceptance Gates

- The default hold-to-talk path still reuses `ah task --voice-prompt-file`.
- Tier-1 does not load ASR/TTS models or browser automation while idle.
- Every backend declares capabilities and passes the shared contract suite.
- Browser-web backends degrade cleanly when login, selectors, permissions, or
  provider limits block automation.
- Benchmarks can compare at least one local ASR, one local TTS, one browser text
  chat backend, and fixture backends on Linux.
- A spoken task dictation can produce a structured task draft and launch the normal
  Agent Harbor task path after explicit user confirmation.
