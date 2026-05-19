---
title: Voice Channel
status: Draft
last_updated: 2026-05-19
---

# Voice Channel

## Summary

The Voice Channel is a [Communication Channel](Communication-Channels.md) implementation that enables spoken interaction with Agent Harbor. It supports two modes: real-time conversation for interactive work and async voice memos for hands-free task submission and status consumption. The key innovation is domain-vocabulary error correction, which uses the [Semantic Index](Semantic-Index.md) to rescue project-specific terms from garbled ASR transcriptions — turning "agent office" back into "AgentFS" and "a seep bridge" into "ACP bridge".

## Goals

- Provide voice as a first-class communication channel for Agent Harbor.
- Correct domain-specific transcription errors using vocabulary from the Semantic Index.
- Support async voice memos: record, transcribe, correct, parse intent, route to Manager Agent.
- Support real-time voice conversation for interactive task discussion.
- Abstract the transcription provider so users can choose between local (Whisper) and cloud ASR.
- Support a backend registry for local ASR/TTS, browser-driven web chat/voice
  sessions, optional official APIs, and deterministic fixture providers. The
  detailed backend design is tracked in
  [Voice Backend System](Voice-Backend-System.md).

## Non-Goals

- Building a general-purpose voice assistant. Voice is a channel to Agent Harbor, not a standalone product.
- Speaker identification or multi-speaker diarization (single-user assumption).
- Voice-controlled IDE operations (voice is for communication, not for controlling the editor).

## Architecture

```
┌──────────────────────────────────────────────────────────────────┐
│  Voice Input                                                      │
│  (microphone / voice memo file)                                   │
└───────────────────┬──────────────────────────────────────────────┘
                    │
           ┌────────▼─────────┐
           │  ASR Engine       │
           │  (Whisper /       │
           │   Cloud ASR)      │
           └────────┬─────────┘
                    │ raw transcript
           ┌────────▼─────────┐
           │  Domain Error     │
           │  Correction       │◄──── Semantic Index vocabulary
           └────────┬─────────┘
                    │ corrected transcript
           ┌────────▼─────────┐
           │  Intent Parser    │
           │  (task / question │
           │   / feedback)     │
           └────────┬─────────┘
                    │
           ┌────────▼─────────┐
           │  Channel Router   │
           │  → Manager Agent  │
           └──────────────────┘

┌──────────────────────────────────────────────────────────────────┐
│  Voice Output                                                     │
│                                                                    │
│  Manager Agent response → TTS Engine → Audio playback             │
└──────────────────────────────────────────────────────────────────┘
```

## Voice as a CommunicationChannel

The Voice Channel implements the `CommunicationChannel` trait from [Communication Channels](Communication-Channels.md):

| Capability         | Value                                    |
| ------------------ | ---------------------------------------- |
| Rich content       | No (audio is inherently linear text)     |
| Attachments        | No                                       |
| Real-time          | Yes (real-time conversation mode)        |
| Threading          | No (conversations are sequential)        |
| Content formats    | "text" (transcribed/synthesized)         |
| Max message length | ~2 minutes per voice memo (configurable) |

```typescript
class VoiceChannel implements CommunicationChannel {
  private transcriber: TranscriptionProvider;
  private tts: TTSProvider;
  private corrector: DomainErrorCorrector;

  channel_id(): string {
    return 'voice';
  }

  async send(message: Message): Promise<SendResult> {
    // Convert message text to speech and play/queue audio
    const audio = await this.tts.synthesize(message.content);
    return this.playOrQueue(audio);
  }

  async receive(options?: { timeout_ms?: number }): Promise<Message | null> {
    // Record audio, transcribe, correct, parse intent
    const audio = await this.recordAudio(options?.timeout_ms);
    if (!audio) return null;
    const raw = await this.transcriber.transcribe(audio);
    const corrected = await this.corrector.correct(raw);
    return this.parseAsMessage(corrected);
  }
}
```

## Two Modes of Operation

### Real-Time Conversation

Interactive, bidirectional voice communication with the Manager Agent. Suited for:

- Discussing task requirements before submission
- Reviewing agent progress verbally
- Providing feedback on completed work
- Quick questions about project state

**Flow:**

1. User initiates voice session (`ah voice start` or WebUI button).
2. Voice Activity Detection (VAD) segments user speech.
3. Each segment is transcribed, corrected, and sent to the Manager Agent.
4. Manager Agent responses are synthesized to speech and played back.
5. Session ends on user command or silence timeout.

### Persistent Voice Call Contract

The real-time path is a persistent voice call, not a sequence of independent
voice memos. A caller opens one call session, streams audio chunks whenever the
user speaks, receives assistant audio events on the same logical session, and
keeps the session alive until either the user or the Manager Agent ends it.

Supported call origins all feed the same call-session core:

- **Communication channels**: Slack, Telegram, Discord, or other adapters that
  support voice calls or voice-message streams.
- **Agent Harbor WebRTC bridge**: browser or native UI clients stream microphone
  audio to Harbor and receive synthesized assistant audio over the same call.
- **Always-on desktop input**: the leader phrase starts a call, the desktop
  process keeps listening while the call is active, and the call ends by policy
  or Manager Agent decision.

The transport contract is:

1. `open_call(source, context)` allocates a stable call id and binds it to the
   Manager Agent conversation state.
2. `push_audio_chunk(call_id, sequence, audio)` appends microphone audio to the
   call. Chunks are sequence-checked and sample-rate-stable within the call.
3. Streaming VAD closes utterances as soon as speech is followed by configured
   silence or max-duration limits.
4. Each closed utterance is sent through the shared voice pipeline: ASR, domain
   correction, first-turn leader stripping when required, artifact policy, and
   Manager Agent routing.
5. The Manager Agent's text reply is passed through the configured TTS backend
   and emitted as an assistant-audio event for the transport to play, upload, or
   forward.
6. The session emits an explicit terminal event with `user_requested`,
   `agent_completed`, `client_closed`, or later `idle_timeout` /
   `transport_lost` style reasons.

Always-on conversation start/end rules:

- Outside a call, always-on mode only forwards audio when the configured
  `<leader>, <suffix> ...` phrase is accepted.
- The first accepted utterance starts a persistent call; the leader phrase is
  activation metadata and is stripped before Manager Agent delivery.
- Once the call is active, follow-up utterances do not need the leader phrase.
- The call remains active until an end phrase such as "end call", "hang up",
  "goodbye", or "that's all" is detected, the Manager Agent marks the
  conversation complete, or a configured idle/maximum-duration policy fires.
- Every origin uses the same ASR/TTS backends and artifact-retention policy, so
  a Telegram call, WebRTC call, and always-on desktop call produce comparable
  transcripts, audio artifacts, and Manager Agent messages.

Initial implementation lives in `ah_voice::VoiceCallSession`. It is deliberately
transport-neutral: adapters push WAV chunks into the session and consume
`UserTurn`, `AssistantAudio`, and `Ended` events. WebRTC, Slack/Telegram voice
adapters, and the desktop always-on listener should be thin bridges around this
session rather than separate voice pipelines.

The REST server now exposes an HTTP chunk bridge for this contract:

- `POST /api/v1/voice/calls` opens a persistent call session. The request selects
  the call source, VAD policy, optional first-turn leader phrase behavior,
  configured TTS voice/sample rate, assistant end phrases, and either a scripted
  responder for deterministic tests or an Anthropic-compatible LLM proxy URL.
- `POST /api/v1/voice/calls/{callId}/chunks` accepts WAV chunks as raw
  `audio/wav` or JSON base64. Responses include any completed `userTurn`,
  `assistantAudio`, and `ended` events emitted by the call core.
- `DELETE /api/v1/voice/calls/{callId}` closes an active call and returns any
  final events.

This bridge is not the final WebRTC transport. It is the production server-side
primitive that WebRTC, channel adapters, and desktop always-on capture can feed
without each transport reimplementing ASR, VAD, TTS, leader stripping, or call
end policy.

### Async Voice Memos

Record-and-send workflow for hands-free task submission. Suited for:

- Submitting tasks while away from keyboard (commuting, walking)
- Recording thoughts and decisions for memory storage
- Dictating feedback responses to agent requests

**Flow:**

1. User records a voice memo (`ah voice memo` or mobile app).
2. Recording is transcribed and domain-corrected.
3. Intent is parsed: task submission, feedback response, memory note, or question.
4. Parsed content is routed to the Manager Agent as a standard message.
5. Confirmation is sent back through the user's preferred channel.

```
User speaks: "Create a new task to add rate limiting to the ACP bridge.
              Use the token bucket algorithm. Look at how we did it
              for the REST API proxy last month."

Raw ASR:     "Create a new task to add rate limiting to the a seep bridge.
              Use the token bucket algorithm. Look at how we did it
              for the rest API proxy last month."

Corrected:   "Create a new task to add rate limiting to the ACP bridge.
              Use the token bucket algorithm. Look at how we did it
              for the REST API proxy last month."

Parsed intent: {
  type: "task_submission",
  prompt: "Add rate limiting to the ACP bridge using token bucket algorithm.
           Reference: REST API proxy rate limiting implementation.",
  references: ["ACP bridge", "REST API proxy"]
}
```

### Desktop Global Audio Entry

The Tier-1 desktop process provides two global audio entry surfaces that feed the
same voice memo / task voice-input pipeline:

- **Hold-to-talk shortcut**: press and hold a configurable global shortcut to
  record; release to finalize and send.
- **Always-on leader keyword**: when explicitly enabled, listen for
  `<leader>, please ...` and capture the utterance following that prefix.

Both surfaces must reuse the `ah task --voice-input` /
`ah task --voice-prompt-file` path exactly. The shared path owns audio
normalization, ASR, domain correction, intent parsing, and Manager Agent routing.
Tier-1 may capture audio and show state, but it must not carry a divergent ASR
implementation or a separate intent parser.

Linux implementation details and measurements are tracked in
[Linux-Desktop-Audio-Entry.md](../Research/Linux-Desktop-Audio-Entry.md). In
short: X11 uses the existing global-hotkey path, Wayland uses the XDG
GlobalShortcuts portal when available, and microphone capture stays on CPAL.
Outstanding macOS and Windows work is tracked in
[Desktop-Audio-Platform-Backlog.md](../Research/Desktop-Audio-Platform-Backlog.md).

Default leader phrase:

```text
Harbor, please ...
```

The leader token is user-configurable so a user can rename the Manager Agent in
speech:

```text
Jarvis, please ...
```

The leading phrase is activation metadata, not prompt content. The content sent
to the Manager Agent is the remainder of the utterance after the recognized
prefix, plus normal voice metadata such as transcript confidence, correction
details, and optional saved-audio path.

Always-on mode is off by default. When enabled, it must be visibly disclosed in
the tray/menu, bound by max-duration and silence-timeout settings, and separately
measured for resident memory, idle CPU, threads, and open audio-device cost. The
baseline Tier-1 process must not keep ASR/TTS models, semantic-index data, or
large rolling buffers resident when always-on is disabled.

## Transcription Pipeline

### Stage 1: Automatic Speech Recognition (ASR)

Raw audio to text. The ASR engine produces the best-effort transcription without domain knowledge.

### Stage 2: Domain Error Correction

The key innovation. ASR engines fail on domain-specific terms because they are trained on general language. The correction stage uses the Semantic Index's vocabulary to fix these errors.

#### How It Works

```typescript
interface DomainErrorCorrector {
  /** Correct domain-specific errors in a transcript. */
  correct(transcript: string): Promise<CorrectionResult>;
}

interface CorrectionResult {
  original: string;
  corrected: string;
  corrections: Correction[];
}

interface Correction {
  original_span: [number, number];
  original_text: string;
  corrected_text: string;
  confidence: number;
  source: 'vocabulary' | 'phonetic' | 'context';
}
```

#### Correction Strategies

**1. Vocabulary Matching**

The Semantic Index maintains a vocabulary table of domain terms. The corrector checks each word/phrase against this vocabulary using:

- Exact match (case-insensitive)
- Edit distance (Levenshtein ≤ 2)
- Phonetic similarity (Soundex/Metaphone)

| ASR Output         | Domain Term    | Match Type            |
| ------------------ | -------------- | --------------------- |
| "agent office"     | "AgentFS"      | Phonetic              |
| "a seep"           | "ACP"          | Phonetic              |
| "fuse adapter"     | "FUSE adapter" | Case correction       |
| "bee and 25"       | "BM25"         | Phonetic + vocabulary |
| "cube drant"       | "Qdrant"       | Phonetic              |
| "sequel light"     | "SQLite"       | Vocabulary            |
| "sequel light vec" | "sqlite-vec"   | Vocabulary            |

**2. Context-Aware Correction**

When vocabulary matching is ambiguous, the corrector uses the Semantic Index to disambiguate:

```
ASR: "check the snap shot provider"
Candidates: "snapshot provider", "FS Snapshot Provider"

Query Semantic Index for "snapshot provider" →
  Top result: CLI-FS-Snapshot-Provider-Selection.md
  → Correct to "FS Snapshot Provider"
```

**3. Compound Term Recognition**

Domain terms are often multi-word. The corrector maintains n-gram patterns from the vocabulary:

- "copy on write" → "Copy-on-Write"
- "long horizon task" → "Long-Horizon Task"
- "milestones dot org" → ".milestones.org"

#### Building the Domain Dictionary

The domain dictionary is rebuilt whenever the Semantic Index updates:

```
1. Extract all unique terms from the vocabulary table.
2. Add known acronyms and their expansions (ACP, AgentFS, FTS5, etc.).
3. Generate phonetic representations for each term.
4. Build n-gram index for multi-word terms.
5. Cache the dictionary for fast lookup during correction.
```

### Stage 3: Intent Parsing

After correction, the transcript is parsed into a structured intent:

```typescript
type VoiceIntent =
  | { type: 'task_submission'; prompt: string; references: string[] }
  | { type: 'feedback_response'; task_id: string; response: string }
  | { type: 'question'; query: string }
  | { type: 'memory_note'; content: string; memory_type: MemoryType }
  | { type: 'command'; action: string; args: Record<string, string> }
  | { type: 'conversation'; text: string }; // fallback for real-time mode
```

Intent parsing can use a lightweight LLM call or rule-based patterns for common intents.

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

## Abstract `TranscriptionProvider` Trait

```typescript
interface TranscriptionOptions {
  language?: string; // BCP-47 language tag
  prompt?: string; // context hint for the model
  temperature?: number; // 0.0–1.0
  word_timestamps?: boolean;
}

interface TranscriptionResult {
  text: string;
  segments: TranscriptionSegment[];
  language: string;
  duration_ms: number;
}

interface TranscriptionSegment {
  text: string;
  start_ms: number;
  end_ms: number;
  confidence: number;
}

interface TranscriptionProvider {
  /** Transcribe audio to text. */
  transcribe(audio: AudioBuffer, options?: TranscriptionOptions): Promise<TranscriptionResult>;

  /** Check if the provider is available (model loaded, API reachable). */
  is_available(): Promise<boolean>;
}
```

### Built-in Providers

Provider details are intentionally split out into
[Voice Backend System](Voice-Backend-System.md). The important distinction is
that browser-backed services can appear in two forms:

- **Browser text chat**: Agent Harbor owns ASR/TTS locally and submits the
  transcribed text to a provider web UI through the chat-service adapter layer.
- **Browser voice dialogue**: the provider web UI owns the voice session, so ASR,
  turn-taking, and TTS may be a single compound `DialogueBackend`.

## Configuration

```toml
[voice]
enabled = false

[voice.transcription]
provider = "whisper_local"     # "whisper_local" | "openai" | "deepgram" | "google"
model = "large-v3"
language = "en"

[voice.tts]
provider = "system"            # "system" | "openai" | "elevenlabs"
voice = "default"
speed = 1.0

[voice.correction]
enabled = true
max_edit_distance = 2
phonetic_matching = true
context_disambiguation = true

[voice.memo]
max_duration_secs = 120
auto_submit = false            # if true, parsed intent is submitted without confirmation
save_audio = true              # keep original audio files
audio_path = ".ah/voice-memos/"

[voice.realtime]
vad_threshold = 0.5
silence_timeout_ms = 2000

[voice.desktop]
hold_to_talk_shortcut = "Super+Alt+Space"
always_on_enabled = false
leader = "Harbor"
leader_suffix = "please"
max_capture_secs = 120
save_audio = true
```

## Crate Architecture

Audio processing is isolated in a dedicated crate so the same pipeline can be embedded in the TUI, WebUI, Electron app, and any other communication channel that receives voice streams. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### `ah-audio` — Shared Audio Processing Library

A Rust library crate that owns all audio concerns: recording, transcription, domain correction, TTS, and VAD. It exposes abstract traits for the ASR/TTS backends and a concrete pipeline that wires them together.

| Responsibility                | Details                                                                                                 |
| ----------------------------- | ------------------------------------------------------------------------------------------------------- |
| `TranscriptionProvider` trait | Whisper local (ONNX), OpenAI, Deepgram, Google Cloud STT                                                |
| `TTSProvider` trait           | System TTS, OpenAI, ElevenLabs                                                                          |
| `DomainErrorCorrector`        | Vocabulary matching (Levenshtein, Soundex/Metaphone), context disambiguation, compound term recognition |
| Voice Activity Detection      | Silero VAD via ONNX Runtime                                                                             |
| Audio I/O                     | Record from mic (cpal), play audio, encode/decode (wav, opus)                                           |
| Domain dictionary builder     | Consumes vocabulary from `semantic-search` crate                                                        |
| Content adapter               | Transforms agent responses for speech (skip code blocks, summarize tables)                              |

```rust
// crates/ah-audio/src/lib.rs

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

| Consumer               | How it uses `ah-audio`                                                         |
| ---------------------- | ------------------------------------------------------------------------------ |
| `ah-cli`               | `ah voice` subcommands: `start`, `memo`, `transcribe`, `correct`               |
| `ah-tui`               | Inline voice input widget (mic icon, push-to-talk)                             |
| WebUI (Electron)       | Voice button calls `ah-audio` via N-API native addon or subprocess             |
| `ah-core`              | Wires `ah-audio`'s `DomainErrorCorrector` to `ah-doc-index` vocabulary updates |
| Communication channels | Any channel receiving voice streams delegates to `ah-audio` for transcription  |

### Developer/Debugging Commands (`ah-cli`)

The `ah voice` commands are developer-facing tools for testing and debugging the audio pipeline:

```bash
# Record audio from microphone (saves to file)
ah voice record --output recording.wav

# Transcribe an audio file
ah voice transcribe recording.wav

# Test domain error correction on text
ah voice correct "check the a seep bridge configuration"

# Rebuild the domain dictionary from the Semantic Index
ah voice rebuild-dictionary

# List available TTS voices
ah voice voices
```

### Task Voice Input

Voice input for tasks is integrated into the `ah task` command rather than being a separate workflow:

```bash
# Record voice, transcribe+correct, use as task prompt
ah task --voice-input

# Use a pre-recorded audio file as the task prompt
ah task --voice-prompt-file recording.wav

# Combine with other task flags
ah task --voice-input --agent claude-code --sandbox local
```

The `--voice-input` flag records audio, runs it through the full transcription pipeline (ASR → domain correction → intent parsing), and uses the result as the task prompt. The `--voice-prompt-file` flag skips recording and processes an existing audio file.

## Cross-References

- [Communication Channels](Communication-Channels.md) — the abstract channel framework this implements
- [Semantic Index](Semantic-Index.md) — provides domain vocabulary for transcription error correction
- [Manager Agent](Manager-Agent.md) — receives parsed voice input and sends voice responses
- [Agent Memory](Agent-Memory.md) — voice memos can create memory entries directly
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
