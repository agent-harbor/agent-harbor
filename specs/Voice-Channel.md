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
  ([Voice enrollment](#voice-enrollment)) is not speaker identification and is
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

### Desktop Global Audio Entry

The Tier-1 desktop process provides two global audio entry surfaces that feed the
same voice memo / task voice-input pipeline:

- **Hold-to-talk shortcut**: press and hold a configurable global shortcut to
  record; release to finalize and send.
- **Always-on leader keyword**: when explicitly enabled, listen for
  `{name}, ...`, the Manager's name at the start of an utterance, and capture
  the utterance following that prefix.

Both surfaces must reuse the `ah task --voice-input` /
`ah task --voice-prompt-file` path exactly. The shared path owns audio
normalization, ASR, domain correction, intent parsing, and Manager Agent routing.
Tier-1 may capture audio and show state, but it must not carry a divergent ASR
implementation or a separate intent parser.

Linux implementation details and measurements are tracked in
[Linux-Desktop-Audio-Entry.md](../docs/research/Linux-Desktop-Audio-Entry.md). In
short: X11 uses the existing global-hotkey path, Wayland uses the XDG
GlobalShortcuts portal when available, and microphone capture stays on CPAL.
Outstanding macOS and Windows work is tracked in
[Desktop-Audio-Platform-Backlog.md](../docs/research/Desktop-Audio-Platform-Backlog.md).

The wake phrase is the Manager's name followed by the request, with no fixed
word in between. For example, a user who named the Manager Vega says:

```text
Vega, run the tests
```

The leader token is the name the user gives the Manager Agent in onboarding
([Manager Name, Wake Detection and Voice Enrollment](#manager-name-and-voice-enrollment)).
The name has no configuration default and no fallback
([The name is the leader token](#the-name-is-the-leader-token)), and "Harbor"
is never a default, a fallback or a suggestion. Until the user has chosen a
name, always-on listening does not run
([Before a name is chosen](#before-a-name-is-chosen)). An optional
`leader_suffix`, empty by default, lets a user who prefers it require a word
after the name (`Vega, please ...`).

The leading phrase is activation metadata, not prompt content. The content sent
to the Manager Agent is the remainder of the utterance after the recognized
prefix, plus normal voice metadata such as transcript confidence, correction
details, and optional saved-audio path.

Always-on mode is off by default. Onboarding offers it, unchecked, in its
Manager name and voice step
([User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup)).
When enabled, it must be visibly disclosed in
the tray/menu, bound by max-duration and silence-timeout settings, and separately
measured for resident memory, idle CPU, threads, and open audio-device cost. The
baseline Tier-1 process must not keep ASR/TTS models, semantic-index data, or
large rolling buffers resident when always-on is disabled.

<a id="manager-name-and-voice-enrollment"></a>

## Manager Name, Wake Detection and Voice Enrollment (☐ planned, approved 2026-11-03 by Zahary Karadjov)

<!-- cspell:words sherpa gigaspeech TitaNet onset mishearings Wiggles Vega Onyx Bonny Rackham Galleon Kiki Zuzu Bowser Euler Altair Rigel Polaris Kraken Hermes Jarvis Siri Alexa -->

_Status:_ ☐ planned, not implemented. The operator, Zahary Karadjov, approved
this section on 2026-11-03 with the answers recorded under
[Decisions](#manager-name-decisions) (drafted for VMP-M9 of
[2026-11-02-Voice-Mode-Prototypes](../milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org)).
Three subsections were written on 2026-11-04 to carry out those answers and
are the implementing agent's wording, approved 2026-11-15 by Zahary Karadjov:
[Before a name is chosen](#before-a-name-is-chosen) (MN-Q10),
[The suggestion pool](#the-suggestion-pool) (the suggestion-pool answer and
MN-Q3) and
[How the listener learns every name](#how-the-listener-learns-every-name)
(MN-Q8). The questions they could not settle (MN-Q14 to MN-Q17) were decided
2026-11-04 by Zahary Karadjov and are recorded under
[Decisions](#manager-name-decisions) with the others; the text those answers
settle is marked as decided where it stands. MN-Q18, decided 2026-11-03 and
2026-11-06 by Zahary Karadjov, settles how onboarding asks for the name (a
Category and a Name dropdown with a default selection the user confirms); with
it, the admitted names by category and the names kept out were written into
[The suggestion pool](#the-suggestion-pool). It replaced the 2026-11-04
wording of a grid of names grouped by style with nothing preselected. Its
default selection, Classical and stars → Vega, was confirmed 2026-11-12 by
Zahary Karadjov
([User-Onboarding.md → Decisions for this step](User-Onboarding.md#manager-name-onboarding-decisions)).
Each rule cites what the prototype in `PoC/voice-mode/wake-and-voice-id/`
measured (`name-selection.md`, `README.md` and its reports, October and
November 2026). The onboarding step
that asks the user for the name is
[User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup).

### The name is the leader token

The Manager's name is the leader token of
[Desktop Global Audio Entry](#desktop-global-audio-entry): the word the user says
first (for example "Vega, run the tests", for a user who named it Vega) to
address the Manager, outside a call in always-on mode and in speech generally.
The user chooses it in onboarding, in a step that cannot be skipped: the user
always picks a suggested name or types one. The step opens with a suggested
name already selected (MN-Q18), which the user confirms or changes; that
selection is not a default name. There is no configuration default, no
fallback, and no value used before the user has confirmed a name. A name used
as an example in this or any other spec is only an example. The name is
activation metadata and is stripped before Manager Agent delivery, as that
section already requires.

The wake phrase is the name alone at the start of the utterance, `{name}, …`,
which is what the prototypes measured (MN-Q1). `leader_suffix` is empty by
default; a user may set one, and the say-it check then measures the phrase with
the suffix.

<a id="before-a-name-is-chosen"></a>

### Before a name is chosen

_Written 2026-11-04 to carry out MN-Q10; approved 2026-11-15 by Zahary Karadjov. The
first and last items below (the `NoManagerName` reason and the tray item,
and onboarding without a person to answer) were decided 2026-11-04 by Zahary
Karadjov (MN-Q14, MN-Q15)._

Nothing supplies a name in place of the user's choice. Until
`voice.desktop.leader` resolves to a name for a workspace
([Configuration](#manager-name-configuration)):

- The always-on listener does not listen for that workspace. When no workspace
  has a name, the listener does not run at all, and switching always-on on is
  refused: `ModeStatus.unavailable_reason` for `AlwaysOnVoice` is
  `ModeUnavailable::NoManagerName`, rendered "Name your Manager first"
  ([User-Onboarding.md → Data Structures](User-Onboarding.md#data-structures);
  MN-Q14). The tray item, whose label would otherwise carry the name, reads
  **Listen for your Manager's name** and is shown disabled. Clicking it does
  not switch the listener on; it opens the naming step (Settings → Voice,
  [User-Onboarding.md → Redoing it and reaching it directly](User-Onboarding.md#manager-name-redoing-it)).
  No name is filled into the label.
- Hold-to-talk, voice memos, `ah task --voice-input` and real-time calls need no
  name and work as before.
- An installation updated from a version that listened for the built-in
  `Harbor, please …` stops listening for it. A leader the user set themselves
  (in configuration, `--voice-leader` or `AH_BACKGROUND_VOICE_LEADER`) is the
  user's choice and is kept, `Harbor` included. A user who completed onboarding
  before the naming step existed is offered the step once
  ([User-Onboarding.md → Redoing it and reaching it directly](User-Onboarding.md#manager-name-redoing-it)).
- Onboarding without a person to answer (`ah onboard --non-interactive` or
  `--defaults`) cannot choose a name. It finishes every other step and leaves
  naming to the next interactive run, which offers the step once (MN-Q11). A
  script that knows the name passes it with `--manager-name <NAME>`
  ([User-Onboarding.md → Onboarding without a person to answer](User-Onboarding.md#manager-name-non-interactive);
  MN-Q15). It never writes a name in its place, not even the naming step's
  default selection (MN-Q18), and always-on voice stays unavailable
  (`NoManagerName`) until a name is chosen.

### Wake detection stages

The always-on listener splits "was `{name}, …` meant for the Manager?" into
stages. The measurements that justify each rule are in the prototype's README
(synthetic set, 8 macOS voices) and `report-me.md` (the developer's own 41
recordings).

1. **Keyword spotter.** The always-on listener runs an open-vocabulary keyword
   spotter in front of the transcript match it uses today (MN-Q2). The spotter
   measured is sherpa-onnx KWS, `gigaspeech-3.3M`: 6 MB, about 1.7% of one
   core. It accepts any name through its tokenizer, so a name the user types
   needs no training run. A dedicated wake model (openWakeWord) detects only
   the phrase it was trained on and needs one training run per name, so it
   does not fit a name each user chooses. The spotter fires about 0.7 s after
   the name starts. Only an utterance the spotter accepts is transcribed; the
   resident budget is in
   [Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword).
2. **Onset rule.** A spotter hit MUST count only when the name starts within
   0.5 s of the VAD speech onset of its segment. On the synthetic set this
   removed every mid-sentence hit ("the harbor", "Honestly, harbor seals":
   24/32 to 0/32) and kept every name-first utterance (the gap was 0.32 s at
   most).
3. **Name confirmation from the transcript.** The listener SHOULD confirm the
   name from the transcript the pipeline produces for the utterance anyway
   (after [domain error correction](#stage-2-domain-error-correction)), and drop
   the turn when its first word is clearly another word. This is today's
   transcript match (`ah task create --voice-required-leader`), now run only on
   the utterances stages 1 and 2 accepted. A small dedicated recogniser MUST
   NOT be a hard gate: whisper tiny.en misheard the name in every one of the
   developer's utterances and dropped 38% of the synthetic positives.
4. **Speaker verification**, only when the user has enrolled (below): the
   utterance's speaker embedding is compared with the enrolled profile, once
   per accepted wake. It does not help against near-misses the user says
   themselves ("Harper, …"). When verification rejects a wake, the tray shows a
   subtle "heard, not acting" cue (MN-Q6) and nothing is sent.

### Vetting rules for a name

A name is offered or accepted only when it passes these rules. They come from
`name-selection.md` → "What makes a good name" and the candidate tables. Rules
3 and 5, the pool's bar and the [say-it check](#the-say-it-check) are measured
with the keyword spotter of stage 1.

1. **It reads as a name and is rare in conversation.** Ordinary words
   (Mentor, Sage, Flint), homophones of common words (Sirius / serious), very
   common first names and existing assistants (Alexa, Siri) are excluded.
2. **Two clear syllables with distinct consonants** do best (Wiggles,
   Sprocket, Biscuit, Alfred, Vega, Onyx). Repeated syllables (Kiki 4/24,
   Zuzu 1/24 detected) and long, vowel-heavy names (Orion 9/24, Polaris 0/24)
   do worst. Short is not a penalty in itself.
3. **The spotter can represent it.** The phone-based spotter needs a
   pronunciation for a name missing from its lexicon (Kraken and Rackham were
   given one by hand). Letter names are weak for a small spotter: "PA" was
   caught 0/6 by the word-piece model and 4/6 by the phone model only with a
   hand-written letter pronunciation, although Whisper heard it 6/6. The
   prototype's routes for such a name are a longer phrase ("Hey PA"), a small
   streaming recogniser as the detector, or a personal wake model.
4. **The recogniser hears it as the name.** Names Whisper large-v3-turbo
   transcribes as another word fail: Euler ("spoiler", 1/16), Altair ("alter",
   4/16), Bowser ("Bosa", 3/16).
5. **It is not confusable with the user's other Manager names.** A name must
   not fire the spotter on another name's clips. Rackham fired 9 times and
   Galleon 3 times on other names. This matters once a user has
   [several Manager names](#several-manager-names).
6. **It does not collide with sentence openers in the user's own accent.**
   This cannot be seen on synthetic voices. "Harbor" scored 18/24 on them but
   was caught in only 5 of the developer's 11 "Harbor, …" utterances (7/11
   after level normalising), fired on "Arbor Day…" and "Harvard…", and was heard
   as "hardware", "however" or "I will" in about 40% of utterances. Only the
   [say-it check](#the-say-it-check) on the user's voice tests this rule.

<a id="the-suggestion-pool"></a>

### The suggestion pool

_The bar and the re-ranking duty were approved 2026-11-03 by Zahary Karadjov
(MN-Q3, and the operator's answer that onboarding offers a large set of
names). The description of the method below was written 2026-11-04 and was
approved 2026-11-15 by Zahary Karadjov. Which names are suggested now and what must happen
before onboarding ships, and the treatment of a name the user types, were
decided 2026-11-04 by Zahary Karadjov (MN-Q17, MN-Q16). The table of admitted
names by category and the list of names kept out were added with MN-Q18,
decided 2026-11-06 by Zahary Karadjov. The Harby entry among the names kept
out records the ranking the operator asked for on 2026-11-12, measured
against the approved bar._

Onboarding offers the user a large set of suggested names, not a handful. A
name enters the pool only by being measured as follows; the prototype's
`rank-names.sh` implements this method, and its results are kept in
`PoC/voice-mode/wake-and-voice-id/name-selection.md`.

1. **Candidates.** A person proposes candidates that pass rules 1 and 2 on
   reading: names, rare in conversation, not existing assistants, mostly two
   syllables with distinct consonants, in the categories onboarding offers
   (Classical and stars, Pets and playful, Helpers and scientists, Maritime).
2. **Synthetic utterances.** Each candidate is rendered to audio files (never
   played aloud) in three name-first requests ("{name}, what's on my calendar
   today?", "{name}, run the unit tests.", "{name}... check why the build
   failed.") by eight English voices with different accents (US, UK, Irish,
   Indian, South African, Australian and two more), 24 clips per name.
3. **Detection.** The keyword spotter of stage 1, with the onset rule of stage
   2, runs over every clip of the run. A name is _detected_ in its own clips;
   a hit on another candidate's clips is a false alarm on another name; a hit
   in a real person's recordings, none of which contain the candidate, is a
   false alarm on real speech. Each name is scored at the spotter setting
   (keyword threshold and boost, and either spotter model) that maximizes
   detections minus twice its false-alarm rates.
4. **Recognition.** The recogniser the transcription pipeline uses
   (Whisper large-v3-turbo in the measurements) transcribes 16 of the clips (two
   phrases per voice). The name is _heard_ when the transcript's first word is
   the name.
5. **Admission bar** (MN-Q3): at least 19 of 24 detected, at least 15 of 16
   heard as the name, and no false alarm, on other names' clips or on real
   speech. A name that passes but reads as an ordinary word (rule 1) stays
   out.
6. **Re-ranking** (MN-Q3). Whenever the spotter (its model or settings) or the
   recogniser changes, the whole pool is ranked again with the new model, and
   names that fall below the bar leave the pool. The duty belongs to whoever
   changes the model, in the same change. A re-rank measures every pool name
   against every other pool name's clips, so that rule 5 holds across the
   whole pool. A name leaving the pool stops being suggested; a user who
   already chose it keeps it.

Synthetic voices are more consistent than people, so the numbers are
optimistic, and a pool name still goes through the say-it check. "Harbor" fails
the bar (see the names kept out, below) and MUST NOT be suggested.

The admitted pool holds 17 names (2026-11-04; Hermes, Onyx and Marbles left
it on 2026-11-12, MN-Q19), listed below by the category onboarding shows them
under. _Detected_ is out of 24 synthetic clips and _heard_ out of 16, one
value per ranking run that measured the name. _Real speech_ is the false
alarms on the developer's 41 recordings; "not measured" marks the names first
ranked in November 2026, without real recordings. The last value in each cell
is the 2026-11-12 run, which ranked every pool name in one batch against every
other pool name's clips, on synthetic clips only. No admitted name had a false
alarm on other names' clips. The prototype's
`PoC/voice-mode/wake-and-voice-id/name-selection.md` keeps the raw reports and
the commands that reproduce them.

<!-- cspell:words Electra Draco Argus Caspian Marbles Rufus Cedric Leopold Silas Sparrow Sprocket Biscuit Jasper Nestor Lyra Darwin Faraday Volta Fermi Turing Gauss Selene Pallas Ceres Talos Tycho Harby -->

| Category               | Name    | Syllables | Detected            | Heard               | Real speech  |
| ---------------------- | ------- | --------- | ------------------- | ------------------- | ------------ |
| Classical and stars    | Apollo  | 3         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Argus   | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Caspian | 3         | 19/24, 19/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Draco   | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Electra | 3         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Classical and stars    | Rigel   | 2         | 20/24, 21/24        | 16/16, 16/16        | none         |
| Classical and stars    | Vega    | 2         | 19/24, 24/24, 21/24 | 15/16, 16/16, 16/16 | none         |
| Pets and playful       | Rufus   | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Pets and playful       | Wiggles | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Helpers and scientists | Alfred  | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Helpers and scientists | Cedric  | 2         | 24/24, 24/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Leopold | 3         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Magnus  | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Helpers and scientists | Silas   | 2         | 21/24, 21/24        | 16/16, 16/16        | not measured |
| Maritime               | Bonny   | 2         | 22/24, 23/24        | 16/16, 16/16        | none         |
| Maritime               | Morgan  | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |
| Maritime               | Sparrow | 2         | 24/24, 24/24        | 16/16, 16/16        | none         |

Names measured and kept out, with the reason, so that they are not proposed
again without new evidence:

- **Below the bar on detection:** repeated syllables (Kiki 4/24, Zuzu 1/24)
  and long or vowel-heavy names (Orion 9/24, Athena 12/24, Polaris 0/24).
  Sprocket and Biscuit (24/24 detected) were heard as the name in only 13 and
  14 of 16 clips.
- **Heard as another word:** Euler ("spoiler", 1/16), Altair ("alter", 4/16),
  Bowser ("Bosa", 3/16), Ceres ("series", 0/16), Pallas ("palace", 2/16),
  Selene ("Celine", 4/16).
- **Failed in a later run:** Lyra passed its first run (21/24, 16/16) and
  failed its second (12/24, 13/16, heard as "Lara"). A name measured more than
  once must meet the bar in every run.
- **Failed the 2026-11-12 run** (MN-Q19, decided 2026-11-12 by Zahary
  Karadjov): Hermes, Onyx and Marbles were admitted on their first runs
  (Hermes and Onyx 21/24, 16/16; Marbles 19/24, 15/16) and fell below the bar
  when the 2026-11-12 run ranked the whole pool on synthetic clips: Hermes
  16/24 detected and 13/16 heard ("hernes", "holmes"), Onyx 18/24 detected,
  Marbles 13/16 heard ("models", the name dropped once). A name must meet the
  bar every time it is measured, as with Lyra, so they left the pool.
- **False alarms:** Rackham fired 9 times and Galleon 3 times on other names'
  clips; "Harbor" fired 5 times on real speech and was heard as the name in
  10/16 clips.
- **Harby** (the operator's question of 2026-11-12, ranked with the whole
  pool and the sound-alikes Harvey and Hardy as confusers): 21/24 detected,
  but heard as the name in only 4 of 16 clips ("Harvey" 4, "hubby" 3, "hobby"
  2, "Habi" 1, the name dropped 2), and 6 false alarms on Hardy's clips. It measures
  worse than Vega in the same run (21/24, 16/16, no false alarm), so it is
  neither suggested nor a candidate default.
- **Scientists:** Faraday, Volta, Fermi, Turing, Edison and Gauss all failed
  the bar, so the helpers and scientists category has no scientist yet.
- **Left out by rule 1 although they met the bar:** Drake (an ordinary word
  and a widely discussed performer's name) and Darwin (the name of macOS's
  kernel, common in a developer's conversation).
- **Letter names:** "PA" was heard 6/6 by Whisper but caught 0/6 by the
  word-piece spotter and 4/6 by the phone spotter only with a hand-written
  letter pronunciation (vetting rule 3).

Seventeen names are more than the handful first recommended, but they are
not yet the large set the operator asked for: they give 2 to 7 names per
category. The pool grows by further ranking runs, each of which needs the
operator's approval of its disk use on the measuring host; the next runs are
listed in `name-selection.md` → "Growing the pool". The prototype's
`check_name_pool.py` checks that the table above and that file's admitted pool
list the same names, categories and measurements.

<a id="the-pool-before-onboarding-ships"></a>

**What is suggested now, and what must happen before onboarding ships**
(MN-Q17, decided 2026-11-04 by Zahary Karadjov). Onboarding suggests all 17
admitted names (20 when MN-Q17 was decided; MN-Q19, decided 2026-11-12 by
Zahary Karadjov, removed Hermes, Onyx and Marbles). The operator chose this
knowingly, with two gaps in the current measurements:

- Ten of the 17 names lack the real-recording check: Electra, Draco, Apollo,
  Argus, Caspian, Rufus, Cedric, Leopold, Magnus and Silas, the names first
  measured in November 2026, were ranked without a real person's recordings.
  For them "no false alarm" covers other names' clips only.
- The three sets of runs that produced the pool (October 2026 and two batches
  in November) were not measured against each other's clips, so rule 5 has
  not yet been measured across the whole pool.

_Note, 2026-11-12:_ the run of that day ranked the 20 names then in the pool
in one batch, on synthetic clips only, and no pool name fired on another's
clips. It did not include a real person's recordings, so it is not the
whole-pool re-rank required below, and that requirement stands unchanged.

Before the naming step ships to users, the pool MUST be grown by further
ranking runs toward the large set described above, and the whole pool MUST
be re-ranked in one run that includes a real person's recordings, so that
every suggested name has met the bar on real speech and rule 5 holds across
the pool. A name that falls below the bar in that run leaves the pool, as in
item 6. Until then the measurements stay as stated here; this requirement
does not block the prototypes milestone (VMP-M9). The commands for both runs
are in `name-selection.md` → "Growing the pool".

**A name the user types** is checked against rules 1 to 5 before it is
accepted, and against rule 6 by the say-it check. The check tells the user
which rule the name fails, in their words ("it sounds like an ordinary word",
"it is close to Onyx, your other Manager"). A name that fails a rule is
accepted after that warning if the user keeps it (MN-Q4). A typed name gets
the vetting-rule warning and the say-it check only: it is not ranked on
synthetic voices as pool names are (MN-Q16, decided 2026-11-04 by Zahary
Karadjov).

<a id="the-say-it-check"></a>

### The say-it check

The user says `{name}, <short request>` five times (MN-Q5). Each take is run
through the same stages 1 to 3 as live detection. The result reports, per take,
whether the spotter caught the name under the onset rule and what the
recogniser heard instead of it (for example "hardware"). Nothing is played
aloud. The check passes when at least 4 of the 5 takes pass; "Harbor" on the
developer's voice (5 of 11 caught, about 40% misheard) is the measured case it
must reject.

The check is the only test of vetting rule 6. Its takes also supply the user's
own mishearings of the name for the
[correction dictionary](#the-name-in-the-correction-and-intent-pass) and, when
the user enrolls, the takes that calibrate the speaker-verification threshold.

Always-on listening is not enabled for a name that failed the say-it check or
whose check was skipped (MN-Q5). Such a name is still the Manager's name in
speech, and the user may run the check again later.

If the microphone is denied, every take is digital silence (the prototype's
README). The check MUST detect that, say how to grant the permission, and offer
to skip, rather than report that the name failed.

### Voice enrollment

Enrollment builds a profile of the user's voice for
[stage 4](#wake-detection-stages). In the prototype the user reads three
passages of about 10 s each (about 30 s of speech), and the profile is the mean
of the L2-normalised speaker embeddings. NeMo TitaNet-small (40 MB, 36 ms per
utterance on one thread) was the most accurate and the fastest model measured.
On the developer's recordings it separated the speaker from every synthetic
impostor (lowest score for the speaker 0.43, highest for an impostor 0.18).

Enrollment is optional. Without it, always-on mode acts on any voice that says
the name. Verifying that the speaker is the one enrolled user is not the
"speaker identification" that [Non-Goals](#non-goals) excludes: only one user is
ever enrolled and nobody is told apart from anyone else (MN-Q12).

- **Threshold.** The threshold is calibrated from the user's own takes (the
  say-it check's takes and the enrollment passages), not fixed (MN-Q6): the
  prototype's threshold differed between the synthetic set (about 0.6 at 1%
  false accepts) and the developer's own set (0.43 at the equal error rate).
  The calibrated threshold is kept with the profile.
- **Rejected wakes** show the subtle "heard, not acting" cue of stage 4.
- **Storage** (MN-Q7). The profile is biometric data. It is sealed into the
  user's vault and synced to the user's devices like a credential
  ([Platform-Login-and-Credential-Sync.md → Voice profiles](Platform-Login-and-Credential-Sync.md#voice-profiles)).
  Without a platform session it stays in this machine's credential store.
- Verification is not expected to reject a replay of the user's own voice.
  Liveness detection is out of the prototype's scope and of this section.

<a id="several-manager-names"></a>

### Several Manager names

Each workspace's Manager MAY have its own name. The listener spots every name
at once (the prototype's spotter takes several keywords, `wakeid --names`), and
an accepted utterance goes to the Manager of the workspace whose name opened
it. The ranking measures each name against the others' clips, which is vetting
rule 5. Two workspaces may not share a name (MN-Q8).

<a id="how-the-listener-learns-every-name"></a>

#### How the listener learns every name

_Written 2026-11-04 to carry out MN-Q8; approved 2026-11-15 by Zahary Karadjov._

- **A workspace's name** is `voice.desktop.leader` resolved for that
  workspace: the configuration layers, with the repo and repo-user scopes of
  the workspace root, as the daemon already resolves a session's configuration
  at its workspace root
  ([Configuration.md → Repository discovery](Configuration.md#repository-discovery)).
  Where the value is stored is the user's choice (MN-Q8): in the user scope it
  names the Manager of every workspace that does not set its own, and in the
  repo scope (shared with the repository's other users) or the repo-user scope
  (personal) of a workspace root it names that workspace's Manager.
- **The workspaces** are the ones in this machine's workspace catalog
  ([Workspaces.md → `ah workspace list`](Workspaces.md#ah-workspace-list)).
  The listener resolves each one's name when it starts, when the catalog
  changes, and when a configuration file in one of those layers changes, and it
  re-registers the spotter's keywords when the set of names changes.
- **The user-scope name** addresses the workspace the launcher has selected,
  for every workspace that inherits it. This is today's behaviour, in which
  an always-on utterance becomes a task in the launcher's workspace.
- **Duplicates are rejected.** Names are compared ignoring case and
  punctuation, as the transcript match compares them. A name set for a
  workspace that equals another workspace's own name, or the user-scope name,
  is refused when it is written by onboarding or Settings → Voice. A duplicate
  that arrives another way (a hand edit, a teammate's repo-scope commit) is
  reported in the tray and in Settings → Voice with the workspaces that share
  it, and the listener does not act on that name for any of them until the user
  renames one. It never guesses which Manager was meant.

<a id="the-name-in-the-correction-and-intent-pass"></a>

### The name in the correction and intent pass

An utterance that opens with the Manager's name goes through the same
[Transcription Pipeline](#transcription-pipeline) as every other utterance; the
wake path has no recogniser or intent parser of its own, as
[Desktop Global Audio Entry](#desktop-global-audio-entry) already requires.

- Each of the user's Manager names is a term of the
  [domain dictionary](#building-the-domain-dictionary), and the mishearings the
  say-it check observed are recorded as its variants, so that
  [Stage 2](#stage-2-domain-error-correction) turns that user's mishearing back
  into the name (for "Harbor" on the developer's voice, "hardware, run the
  tests" into "Harbor, run the tests").
- The names SHOULD also be passed in the transcription `prompt`
  ([`TranscriptionOptions`](#abstract-transcriptionprovider-trait)). In the
  prototypes (VMP-M6, `PoC/voice-mode/latency/README.md` → "STT prompt"), the
  identifiers on screen passed as the prompt also fixed ordinary mishearings of
  names, and a prompt of unrelated words changed nothing.
- Name confirmation ([stage 3](#wake-detection-stages)) reads the corrected
  transcript. The name is stripped before
  [Stage 3: Intent Parsing](#stage-3-intent-parsing), so the intent is parsed
  from the request alone.

Routing stays as specified above: the intent pass does not answer requests
without a Manager Agent turn (MN-Q9). With a speech-to-speech talker, which
hears the user's audio directly, the correction and intent pass applies only to
the transcript the brain receives.

<a id="manager-name-configuration"></a>

### Configuration

This section names the configuration values; where each is stored is the
user's choice of scope, as for every setting
([Configuration.md](Configuration.md), MN-Q8).

- `voice.desktop.leader` — the Manager's name. No default: the naming step's
  default selection (MN-Q18) is written only when the user confirms it.
- `voice.desktop.leader_suffix` — an optional word required after the name.
  Default empty.
- `background.always-on-voice` — always-on listening, the resident-mode key
  the background process saves and reads
  ([Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword)).
  Onboarding switches it through the resident-mode API
  (`set_mode(ResidentMode::AlwaysOnVoice, …)`,
  [User-Onboarding.md → Manager Name and Voice Setup](User-Onboarding.md#manager-name-and-voice-setup)),
  not by writing the key.

Today the background process reads the leader only from `--voice-leader` /
`AH_BACKGROUND_VOICE_LEADER`, so it MUST also read the saved key, per workspace
as above. The voice profile is a sealed vault object, not a configuration value.

<a id="manager-name-decisions"></a>

### Decisions

MN-Q1 to MN-Q13 were approved 2026-11-03 by Zahary Karadjov. MN-Q14 to
MN-Q17, raised on 2026-11-04 while carrying those out, were decided 2026-11-04
by Zahary Karadjov.

- **MN-Q1:** the wake phrase is `{name}, …`, as the prototypes measured it.
  `leader_suffix` is empty by default.
- **MN-Q2:** the always-on listener puts the open-vocabulary keyword spotter
  and the onset rule in front of the transcript match. The Tier-1 PRD's
  resident budget includes the spotter (about 6 MB and 1.7% of a core).
- **MN-Q3:** a name is admitted to the suggestion pool at 19/24 detected or
  better, 15/16 heard as the name or better, and no false alarm. The pool is
  re-ranked whenever the spotter or the recogniser changes, by whoever changes
  the model.
- **MN-Q4:** a typed name that fails a vetting rule is accepted after a
  warning.
- **MN-Q5:** the say-it check records 5 takes, and 4 must pass. Always-on is
  not enabled for a name that failed the check or skipped it.
- **MN-Q6:** the speaker-verification threshold is calibrated from the user's
  own takes. A rejected wake shows a subtle "heard, not acting" cue.
- **MN-Q7:** voice profiles are sealed into the user's vault and synced like
  credentials.
- **MN-Q8:** the spec defines the configuration value names only; the user
  chooses the scope they are stored in (user, repo or repo-user). The single
  desktop listener learns every workspace's name, and duplicate names across
  workspaces are rejected.
- **MN-Q9:** the routing already specified stays. With a speech-to-speech
  talker the correction and intent pass applies only to the transcript the
  brain receives.
- **MN-Q12:** verifying that the speaker is the one enrolled user is not the
  excluded "speaker identification". Voice enrollment and stage 4 stay.
- **MN-Q14:** `ModeUnavailable` gains `NoManagerName`, rendered "Name your
  Manager first", reported for `AlwaysOnVoice` while no workspace has a name.
  The tray item then reads "Listen for your Manager's name", is disabled, and
  opens the naming step when clicked
  ([Before a name is chosen](#before-a-name-is-chosen)). The `ResidentMode` API
  change is approved.
- **MN-Q16:** a name the user types is not ranked on synthetic voices. It gets
  the vetting-rule warning and the say-it check only.
- **MN-Q17:** onboarding suggests all the admitted names now: 20 when it was
  decided, 17 since MN-Q19, 10 of which lack the real-recording check. Before
  onboarding ships, the pool is grown and re-ranked with real recordings
  ([What is suggested now](#the-pool-before-onboarding-ships)). This no longer
  blocks VMP-M9.
- **MN-Q19** (decided 2026-11-12 by Zahary Karadjov): Hermes, Onyx and
  Marbles, which fell below the bar in the 2026-11-12 run, leave the pool now.
  A name must meet the bar every time it is measured, as with Lyra. The pool
  goes to 17 names; the three are listed with the names kept out in
  [The suggestion pool](#the-suggestion-pool).
- MN-Q10, MN-Q11, MN-Q13, MN-Q15 and MN-Q18 (the category and name dropdowns
  with a default selection) are recorded in
  [User-Onboarding.md → Decisions for this step](User-Onboarding.md#manager-name-onboarding-decisions).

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
