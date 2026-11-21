---
title: Voice Channel
status: Draft
last_updated: 2026-11-17
---

# Voice Channel

<!-- cspell:words ASR TTS VAD WebRTC WebSockets MCP getUserMedia getDisplayMedia sideband orchestrator-workers -->

## Summary

The Voice Channel is a [Communication Channel](Communication-Channels.md) implementation that enables spoken interaction with Agent Harbor. It supports two modes: real-time conversation for interactive work and async voice memos for hands-free task submission and status consumption. The key innovation is domain-vocabulary error correction, which uses the [Semantic Index](Semantic-Index.md) to rescue project-specific terms from garbled ASR transcriptions — turning "agent office" back into "AgentHarborFS" and "a seep bridge" into "ACP bridge".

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
  Verifying that the speaker is the one enrolled user
  ([Voice enrollment](Voice-Activation.md#voice-enrollment)) is not speaker identification and is
  in scope (MN-Q12, approved 2026-11-03 by Zahary Karadjov).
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
- **WebUI**: push-to-talk, hold-to-talk, and explicitly enabled always-on audio
  modes all bind to the same call-session contract.
- **Desktop push/hold-to-talk**: native desktop capture uses the same call core
  while exposing platform-specific capture indicators.
- **Always-on desktop input**: the leader phrase starts a call, the desktop
  process keeps listening while the call is active, and the call ends by policy
  or Manager Agent decision.

The transport contract is:

1. `open_call(source, context)` allocates a stable call id and binds it to the
   Manager Agent conversation state.
2. `push_audio_chunk(call_id, sequence, audio)` appends microphone audio to the
   call. Chunks are sequence-checked and sample-rate-stable within the call.
3. Streaming VAD proposes the end of an utterance once speech is followed by
   the configured silence, or at the max-duration limit. A semantic turn-end
   model may retract that end (a veto) while the user's turn could still
   continue; a retraction must land before any reply audio is audible, and
   the reply it cancels is not heard. When the model holds the turn open, a
   silence fallback ends it.
4. Each closed utterance is sent through the shared voice pipeline: ASR, domain
   correction, first-turn leader stripping when required, artifact policy, and
   Manager Agent routing.
5. The Manager Agent's text reply is passed through the configured TTS backend
   and emitted as an assistant-audio event for the transport to play, upload, or
   forward. When the live responder is a speech-to-speech talker
   ([Real-Time Manager Call Orchestration](#real-time-manager-call-orchestration)),
   the talker's audio is the assistant-audio event, and the text it reports
   is recorded as the assistant's turn.
6. The session emits an explicit terminal event with `user_requested`,
   `agent_completed`, `client_closed`, or later `idle_timeout` /
   `transport_lost` style reasons.

_Steps 3 and 5: from the voice prototypes' findings (SP2 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

Always-on listening does not start a call: a call starts only from a call request or an
urgent call. What a wake phrase starts is specified in
[Voice Activation](Voice-Activation.md#always-on-listening). During a call, follow-up
utterances need no leader phrase, and the call ends on an end phrase ("end call", "hang
up", "goodbye", "that's all"), when the caller marks the situation decided, or by the idle
or maximum-duration policy. Every origin uses the same ASR/TTS backends and
artifact-retention policy.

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

### Real-Time Manager Call Orchestration

Manager calls use a two-layer agent shape:

1. **Live Manager Responder**: a latency-optimized voice agent that owns the
   spoken turn, call state, interruptions, and user-facing answer.
2. **Manager Thinking Assistants**: background sub-agents that gather context,
   update memory/context files, inspect active Harbor state, and report concise
   findings back to the live responder.

The voice prototypes (`PoC/voice-mode/`, "Findings") built this shape as a
talker, a brain and a conductor, and measured it:

- The live responder may be a **speech-to-speech talker**: one model that
  hears the user's audio and answers in audio, with no separate ASR or TTS
  on its path. It must accept text inserted into its conversation (the
  thinking assistants' findings) and report the text of what it said.
- A **conductor** owns the microphone and speaker. It detects the end of the
  user's turn, sends the audio to the talker and to ASR at once, keeps one
  conversation record, gives the thinking assistant the user's words and
  what the talker said, and inserts findings into the talker's conversation.
- The thinking assistant never speaks to the user directly.

Why: on the operator's desktop under its everyday load, the talker's first
audible reply came 1.08-2.96 s (median) after the end of speech on every
measured path, while an agent session took 16-94 s to its first answer to a
workspace question without pre-fetched facts.

_From the voice prototypes' findings (SP1 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

This follows the voice-agent guidance that browser/client voice agents should
prefer WebRTC where possible, while server-side integrations can use WebSockets
or equivalent streaming transports. It also follows the guidance that live voice
agents should stay focused, receive critical information in the prompt, and use
handoffs or specialized agents for work outside the immediate conversation
([OpenAI Voice agents](https://platform.openai.com/docs/guides/voice-agents)).
The same design matches the orchestrator-workers pattern for complex work whose
subtasks are not fully known upfront
([Anthropic Building Effective Agents](https://www.anthropic.com/engineering/building-effective-agents))
and the lead-agent/subagent research pattern where subagents gather filtered
findings for a lead agent to synthesize
([Anthropic multi-agent research system](https://www.anthropic.com/engineering/built-multi-agent-research-system)).

The live responder must optimize for conversational responsiveness:

- Use the fastest available voice backend that satisfies the user's configured
  local/cloud preference.
- Prefer local ASR/TTS backends when configured; browser/web-interface backends
  and optional official API backends remain fully supported.
- Keep spoken answers brief unless the user explicitly asks for detail.
- Disable or minimize deep reasoning for the live responder where the selected
  model/backend exposes that control.
- Ask a clarifying question or propose the next step when the request is
  ambiguous, interrupted, or deviates from the current plan
  ([Microsoft conversation design](https://learn.microsoft.com/en-us/power-platform/well-architected/experience-optimization/conversation-design)).
- Immediately acknowledge long-running work and delegate exploration to thinking
  assistants instead of blocking the voice turn.
- Treat barge-in/interruption as normal: stop or duck TTS playback, capture the
  user's new utterance, and update the call state without losing the assistant
  work already in progress.

When an official realtime API is used, the server should prefer a sideband
control channel so Agent Harbor can monitor the session, update instructions,
and answer tool calls while the client owns microphone and speaker media
([OpenAI server-side controls](https://platform.openai.com/docs/guides/realtime-server-controls)).
Realtime prompt updates should use clear bullet instructions, examples,
precision around tool use, explicit unclear-audio behavior, short speech
guidance, and VAD/session update configuration. OpenAI's realtime prompting
guide emphasizes precise non-conflicting bullets and explicit behavior for
unclear, partial, noisy, silent, or unintelligible audio
([OpenAI Realtime prompting guide](https://cdn.openai.com/API/docs/realtime-prompting-guide.pdf)).
When using realtime voice agents, prefer low reasoning effort for the live
session, use interruption/VAD hooks to keep state current, and delegate complex
backend work through tools or handoffs instead of making the spoken responder
block on deep work
([OpenAI Agents SDK voice docs](https://openai.github.io/openai-agents-js/guides/voice-agents/build/),
[OpenAI Python realtime guide](https://openai.github.io/openai-agents-python/realtime/guide/)).

#### Live Responder Prompt Contract

Every live-manager call assembles a special voice-mode prompt. It is distinct
from the normal Manager Agent prompt because the spoken turn must finish quickly.
The prompt must contain:

- Active call id, source, user identity/channel identity, locale, configured
  consent policy, and audio/TTS backend ids.
- The current task/project/session/page/channel snapshot summary, so the first
  answer does not require a tool call for critical context. It must fit the
  live responder's context limit; for a speech-to-speech talker, the screen
  summary goes in as a conversation item while the user is silent and the
  talker idle, not in the instructions, where each 1000 tokens delayed the
  first reply by about 0.4 s in the prototypes. (MiniCPM-o 4.5 on a 24 GB
  GPU answered reliably with up to about 4000 tokens of context.)
- A latency-first response contract: keep the live responder's reasoning off or
  minimal where the backend supports it, answer quickly, usually with one short
  spoken response, avoid reading logs/code/tables aloud, and say when details
  will be placed in the UI or context file.
- A clarification/fallback contract: only act on clear audio or text; when audio
  is unclear, partial, noisy, silent, or unintelligible, or the request is vague
  or incomplete, ask one brief clarification or fallback question before acting.
- A delegation contract: immediately assign any exploration, repository
  inspection, active task discovery, project/session discovery, or context
  gathering to asynchronous Manager Thinking Assistants instead of blocking the
  spoken turn. The live responder must not state facts about the user's work,
  repositories, tasks or sessions that are neither in its prompt nor in a
  finding; it acknowledges the request in one short sentence and waits for
  the finding. An instruction in the prompt is not enough to meet this: the
  implementation must test it on spoken workspace questions.
- An assistant-work contract: thinking assistants may use deeper reasoning,
  parallel tool calls, and subagents as appropriate, while the live responder
  stays available for real-time speech.
- A to-do/context-file contract: maintain a call-specific to-do/context file
  through existing Context File and Agent Memory mechanisms and expose it as a
  UI context resource for the call.
- A reporting contract: thinking assistants report frequently to the live
  responder with concise ranked findings, blockers, and next actions; stale or
  missing reports must remain visible in the call context.
- A safety contract: ask before mutating tasks/sessions/projects, launching
  agents, stopping active work, or exposing captured page/screen/channel/desktop
  context outside the current call.
- An interruption contract: accept mid-answer corrections, stop or duck local
  playback where possible, align conversation state with what the user actually
  heard, update the current goal, and do not continue stale speech after
  barge-in. Transport-specific mechanics vary, especially for remote or delayed
  playback such as telephony.

_The snapshot and delegation items: from the voice prototypes' findings (SP3 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

Prompt assembly is testable output, not hidden glue. The implementation must
provide deterministic prompt snapshots for fixture call contexts and must verify
that brief-response, clarification, delegation, to-do/context-file, REST/API
discovery, frequent reporting, consent, interruption, and source-context clauses
are present.

#### Manager Thinking Assistant Contract

Thinking assistants are background Manager Agent workers scoped to a live call.
They do not speak to the user directly unless the live responder explicitly
forwards a finding. Each assistant receives a narrow objective, tool permissions,
deadline, and reporting cadence.

Each assistant's first prompt carries the workspace facts a spoken question
most often needs, gathered before the question: at least the workspace's
repositories and the branch each is on. In the voice prototypes this took a
workspace question from a median of 29.3 s ("which branch is the platform
repo on") and 33.7 s ("which repositories are in this workspace") to 2.6 s
and 3.8 s: one model request and no tool call, where without the facts the
agent made 2-15 model requests and 2-23 tool calls.

A finding is delivered to the user as soon as the user is not speaking. It
must not wait long behind a reply that only holds the turn: a holding reply
is limited to one short sentence, so the finding follows it quickly and
nothing is cut off (decided 2026-11-17 by Zahary Karadjov). In the
prototypes, with pre-fetched facts, findings were ready 2.3-3.9 s after the
end of speech and heard 4.7-19.9 s after it, because they waited for the
talker's own reply to end.

Assistants run as agent sessions that Agent Harbor starts through its ACP
server, with the same account selection as any other session
([ACP.md](ACP.md), "Credentials").

_From the voice prototypes' findings (SP4 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

Assistant responsibilities:

- Maintain or update a call-specific to-do/context file through existing Context
  File and Agent Memory mechanisms. Treat that file as a call UI context
  resource, not hidden scratch state.
- Report frequently to the live responder with short, ranked findings and
  blockers, plus the next action the assistant intends to take.
- Read ground truth from Agent Harbor REST/API resources, MCP-style resources,
  and environment state rather than relying on stale prompt assumptions.
- Pause and ask the live responder for human feedback when consent is required
  or a blocker cannot be resolved safely.
- Leave durable notes for the next Manager session when the call ends.

The assistant tool surface should look like MCP concepts even when implemented
over Agent Harbor REST first: resources provide context by stable URI with
annotations, prompts are user-controlled reusable templates, and tools are
model-controlled operations whose invocation stays visible for user trust
([MCP resources](https://modelcontextprotocol.io/specification/2025-06-18/server/resources),
[MCP prompts](https://modelcontextprotocol.io/specification/2025-06-18/server/prompts),
[MCP tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools)).
The architecture follows an orchestrator-workers pattern: the live manager acts
as lead/orchestrator for speech while background assistants perform dynamically
delegated work, use tool feedback as ground truth, persist plans in memory, and
report compact findings back for synthesis
([Anthropic effective agents](https://www.anthropic.com/engineering/building-effective-agents),
[Anthropic multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system)).
Conversation fallbacks should recover gracefully with clarification questions
for vague or incomplete input instead of ending the interaction abruptly
([Microsoft conversation design](https://learn.microsoft.com/en-us/power-platform/well-architected/experience-optimization/conversation-design)).

Assistants must be able to discover:

- Active workspaces, projects, tasks, sessions, agents, and pending feedback.
- Current communication-channel context, including Slack/Telegram/Discord origin,
  thread/call ids, message ids, user/channel metadata, and recent transcript
  summary when policy allows it.
- WebUI page context: current route, selected workspace/project/task/session,
  visible panel, focused artifact, and selected text or file references.
- Desktop context: active app/window title, capture mode, screen/window snapshot
  references, and user-approved OCR/vision summaries.
- Voice call context: current transcript, partial utterance, VAD state, TTS
  playback state, selected ASR/TTS engines, and call lifecycle events.
- Eye-tracking signals: gaze target, dwell time, and attention shifts,
  only after an explicit opt-in capability and disclosure surface exists.
  (☐ FES-AREQ8, stated by the developer on 2026-11-04: in continuous-listening
  mode, voice input is correlated with eye-tracking data, so the user can
  comment on what they are currently looking at or scrolling through.) A
  front-end that tracks gaze reports **gaze context** for the moments an
  utterance spans: timestamped records of the semantic object under the gaze
  (the front-end's own identifier and kind for it, a short label, and a
  reference the agent can resolve, such as a file and line or a resource URL),
  dwell time and scroll movement. Mapping screen positions to semantic objects
  is the front-end's job, because only it knows what it shows; Agent Harbor
  receives semantic records, never raw gaze coordinates or camera frames. The
  transcript and the gaze context of the same span reach the manager together,
  and the routing decides what of it to cite, as for any other context.

Assistants may intervene in active projects, tasks, and sessions through
existing Agent Harbor orchestration APIs only inside consent boundaries:

- Read-only discovery is allowed when the call/source policy grants it.
- Mutating actions require explicit user consent unless the user configured a
  narrow standing authorization.
- Destructive or hard-to-reverse actions require a confirmation turn with the
  action target, expected effect, and rollback limits.
- All interventions are audit logged with the call id, assistant id, tool/API
  surface, request, result, and consent basis.

#### Source-Specific Context Snapshot APIs

The persistent call API may reuse existing REST endpoints where sufficient.
Where existing APIs cannot provide an atomic, policy-filtered snapshot, the
voice-manager implementation must add endpoints equivalent to:

```text
GET /api/v1/voice/calls/{callId}/context
GET /api/v1/manager/context-snapshot?source={source}&workspaceId={workspaceId}
GET /api/v1/manager/voice-descriptors
POST /api/v1/manager/thinking-assistants
POST /api/v1/manager/thinking-assistants/{assistantId}/reports
POST /api/v1/manager/thinking-assistants/{assistantId}/interventions
```

`GET /api/v1/manager/voice-descriptors` is REST metadata for future MCP and UI
wiring, not a standalone MCP server. It returns deterministic descriptor lists
for manager voice resources, user-controlled prompt templates, and tool or
intervention surfaces without looking up tasks, initializing audio/model
backends, mutating call state, or embedding private context.

The snapshot response must include stable resource URIs for context objects
rather than inlining unbounded content. Each item includes provenance, freshness,
redaction status, and whether it came from WebUI, desktop, channel adapter,
REST, MCP-style resource, or memory/context-file storage.

Required snapshot fields:

- `call`: call id, source, lifecycle state, participant/channel identity, and
  backend ids.
- `workspace`: workspace id, active project ids, recent Manager heartbeat state.
- `project`: current project/task/session focus, pending feedback, blockers, and
  recent activity.
- `surface`: WebUI route/selection or desktop app/window/screen-context handles.
- `channel`: Telegram/Slack/etc origin metadata and recent thread/call summary.
- `memory`: relevant memory/context-file resource URIs and update permissions.
- `consent`: allowed capture scopes, standing authorizations, and actions that
  require explicit confirmation.

### WebUI And Desktop Voice Surfaces

The WebUI must expose:

- Push-to-talk and hold-to-talk controls that clearly show recording state.
- An explicitly enabled always-on audio mode with leader/wake configuration.
- TTS engine and voice selection, including local engines, browser/web-interface
  engines, and optional official API engines.
- Call state: idle, connecting, listening, user speaking, thinking, assistant
  speaking, interrupted, reconnecting, ended, and error.
- Transcript and assistant-report surfaces that separate live spoken content
  from background assistant findings.
- Consent prompts for mutating interventions and for using page/channel/desktop
  context outside read-only summaries.

Browser microphone capture must use secure contexts and explicit user
permission as required by `getUserMedia`
([MDN getUserMedia](https://developer.mozilla.org/docs/Web/API/MediaDevices/getUserMedia)).
Screen/window context capture must use a separate user activation and cannot
assume persistent permission
([MDN getDisplayMedia](https://developer.mozilla.org/en-US/docs/Web/API/MediaDevices/getDisplayMedia)).

Desktop surfaces must disclose:

- Active microphone capture and whether audio is push-to-talk, hold-to-talk,
  call-active, or always-on leader mode.
- Whether screen/window context capture is off, metadata-only, screenshot/OCR,
  or vision-summary mode.
- Which app/window/screen is currently included, when applicable.
- A one-click stop action for audio capture and a separate one-click stop action
  for screen-context capture.
- Recent capture events and retained artifacts, with delete controls governed by
  the artifact-retention policy.

### Real-Time Manager Call Acceptance Criteria

Milestone VMC1 - Prompt And Call-State Foundation:

- Implement deterministic prompt assembly for live-manager voice mode.
- Add call-state models for source, lifecycle, backend ids, consent scope,
  transcript, TTS playback, and assistant-report summary.
- Tests:
  - Prompt snapshot tests cover WebUI, Telegram, desktop push-to-talk, and
    always-on leader wake sources.
  - Prompt tests assert brief-response, low/deep-reasoning controls where
    supported, delegation, interruption, and consent clauses.
  - Call-state serialization tests cover reconnect, interruption, and end
    reasons.

Milestone VMC2 - Context Snapshot REST Surface:

- Add or reuse REST endpoints that produce atomic, policy-filtered call context
  snapshots with stable resource URIs.
- Add deterministic REST-exposed MCP-style resource/prompt/tool descriptors for
  the same context and intervention surfaces, then reuse that contract when the
  MCP server layer is available.
- Tests:
  - REST integration tests cover active projects, tasks, sessions, current
    channel context, WebUI page context, Telegram origin metadata, desktop
    screen/window metadata, and redacted unavailable fields.
  - Permission tests prove screen/window context and channel history are omitted
    without consent.
  - Contract tests verify resource URIs, freshness, provenance, and redaction
    metadata.

Milestone VMC3 - Thinking Assistants:

- Launch manager thinking assistants from live calls with narrow objectives,
  deadlines, and report cadence.
- Persist assistant to-do/context updates through existing context-file/memory
  mechanisms.
- Allow read-only discovery by default and gated interventions through existing
  orchestration APIs.
- Tests:
  - Assistant lifecycle tests cover spawn, periodic report, context-file update,
    blocker escalation, and call-end summary.
  - Intervention tests cover consent required, consent granted, standing
    authorization, denied action, and audit log emission.
  - Failure tests cover assistant timeout and stale report handling without
    blocking the live responder.

Milestone VMC4 - Persistent Streaming Call Behavior:

- Keep one call session alive across multiple user turns from WebRTC,
  WebSockets/server-side bridges, Telegram/Slack/etc adapters, WebUI, desktop
  push/hold-to-talk, and always-on leader mode.
- Support barge-in, reconnect, idle timeout, maximum duration, and explicit hang
  up.
- Tests:
  - Streaming REST/WebSocket fixture tests cover chunk ordering, duplicate
    chunks, reconnect, and terminal events.
  - Persistent-call regression tests prove follow-up utterances after leader wake
    do not need the leader phrase.
  - Local ASR/TTS and browser/official-backend fixture tests prove backend
    selection does not change call semantics.

Milestone VMC5 - WebUI And Desktop Surfaces:

- Add WebUI controls for push-to-talk, hold-to-talk, always-on audio mode, TTS
  engine/voice selection, transcript, assistant findings, and call state.
- Add desktop disclosure surfaces for active microphone capture and
  screen-context capture.
- Tests:
  - WebUI component/integration tests cover audio mode controls, call-state
    transitions, TTS selection, permission prompts, and interruption UI.
  - Desktop UI tests cover capture indicators, screen-context disclosure, stop
    actions, and artifact-retention controls.
  - Accessibility tests cover keyboard operation and visible state changes.

Milestone VMC6 - End-To-End Synthetic Audio Calls:

- Build deterministic synthetic audio scenarios for live manager calls.
- Exercise the full path from audio chunks through ASR, domain correction, live
  responder prompt, thinking assistant report, optional intervention consent,
  TTS output, and durable context-file/memory update.
- Tests:
  - E2E WebUI call: push-to-talk asks about current task, thinking assistant
    gathers project state, live responder answers briefly, and TTS emits audio.
  - E2E Telegram call: voice stream carries Telegram origin metadata and
    redacts channel history without consent.
  - E2E desktop call: always-on leader starts the call, desktop context is
    disclosed, screen capture requires explicit activation, and hang-up ends the
    session.
  - E2E intervention: assistant proposes pausing a task, live responder asks for
    consent, user approves, orchestration API applies the change, and the audit
    log links it to the call.

This section is a planning contract. It does not claim that the real-time
Manager call implementation is complete.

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

## Transcription Pipeline

### Stage 1: Automatic Speech Recognition (ASR)

Raw audio to text. The ASR engine produces the best-effort transcription.
When screen context is captured, the identifiers on screen are passed as the
transcription `prompt` ([`TranscriptionOptions`](#abstract-transcriptionprovider-trait)),
so that identifiers the user reads aloud come back as written. In the voice
prototypes this cut the exact-identifier word error rate from 0.74 to 0.49 on
40 identifier-heavy utterances, with no measurable latency (0.261 s without
the prompt, 0.262 s with it); identifiers from another screen changed
nothing. Recall of the identifiers was still 0.27, so Stage 2 remains needed.

_From the voice prototypes' findings (SP5 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by Zahary Karadjov._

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

| ASR Output         | Domain Term     | Match Type            |
| ------------------ | --------------- | --------------------- |
| "agent office"     | "AgentHarborFS" | Phonetic              |
| "a seep"           | "ACP"           | Phonetic              |
| "fuse adapter"     | "FUSE adapter"  | Case correction       |
| "bee and 25"       | "BM25"          | Phonetic + vocabulary |
| "cube drant"       | "Qdrant"        | Phonetic              |
| "sequel light"     | "SQLite"        | Vocabulary            |
| "sequel light vec" | "sqlite-vec"    | Vocabulary            |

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
2. Add known acronyms and their expansions (ACP, AgentHarborFS, FTS5, etc.).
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
# Always-on listening is the resident-mode key background.always-on-voice,
# not a [voice.desktop] key (Slint-Tier1-Launcher-PRD.md).
# leader: the Manager's name, chosen in onboarding. No default.
# leader = "Vega"   # example only; there is no default
leader_suffix = ""             # optional word required after the name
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
