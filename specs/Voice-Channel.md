---
title: Voice Channel
status: Draft
last_updated: 2026-11-27
---

# Voice Channel

<!-- cspell:words ASR TTS VAD WebRTC WebSockets MCP getUserMedia getDisplayMedia sideband orchestrator-workers WCALL -->

## Summary

The Voice Channel is the [Communication Channel](Communication-Channels.md) for **prepared calls**: an agent that needs the user on a specific situation calls the user, after writing a **call brief** that primes both the live responder and the thinking assistant, so that the call's questions are answered fast and from facts. A call is either a **call request**, which waits until the user accepts it, or an **urgent call**, which the Manager places on its own initiative when a matter cannot wait, within the limits of [Urgent Calls](#urgent-calls). Voice input outside a call — dictating a task, narrating feedback on a waiting session, voice memos — is specified with each surface that offers it and in [Voice Activation](Voice-Activation.md), [Voice Transcription](Voice-Transcription.md), [Voice Read-Back](Voice-Read-Back.md) and [Voice Dictation Intents](Voice-Dictation-Intents.md); gaze in [Eye Tracking](Eye-Tracking.md).

## Goals

- Let an agent call the user about a specific situation: through a call request the user accepts, or, when the matter is urgent, by an urgent call the Manager places.
- Prime the live responder and the thinking assistant with the same call brief, prepared before the call is offered, so the call's questions are answered from facts.
- Keep urgent calls rare, justified, declinable and accountable: a closed list of reasons, a per-situation and per-day budget, and a record of every call and its outcome.
- Keep the live responder's first audible reply within the first-reply budget (`[voice.call] first_reply_budget_s`, default 3 s; the prototypes measured 1-3 s), and let a finding reach the user without waiting behind a long holding reply.
- Confirm every decision made in a call by reading it back before it is recorded.
- Support a backend registry for the live responder (local, browser-driven, official API, fixtures); the detailed backend design is tracked in [Voice Backend System](Voice-Backend-System.md).

_Summary, Goals and Non-Goals: re-scoped to prepared calls, approved 2026-11-21 by ZK._

## Non-Goals

- Voice input outside a call (dictation, review narration, voice memos): see the voice-input specs named in the Summary and each surface's PRD.
- Calls that open the microphone without the user answering or asking. An urgent call rings; it never listens before the user answers. A voice app's `call` opens after the user's own verified trigger, which is the user asking ([Voice Apps](Voice-Apps.md)).
- A built-in general-purpose voice assistant. What a voice session can do comes from the voice apps the user installs and the workspaces and tools they are given ([Voice Apps](Voice-Apps.md)); Agent Harbor ships the channel, not the assistant.
- Multi-speaker diarization within a call. A call has one user. Telling enrolled household
  members apart to gate a voice app's trigger is in scope
  ([Voice Apps → Speaker Gating](Voice-Apps.md#speaker-gating)); it is a signal, never
  authentication.
- Voice-controlled IDE operations (voice is for communication, not for controlling the editor).

_Non-Goals 2, 3 and 4 amended for voice apps, approved 2026-11-27 by ZK (voice-apps question 2, D5 and D6)._

## Architecture

```
 session ──(proposal)──► Manager ── writes ──► call brief (+ "Why now" if urgent)
                            │                        │
           ┌────────────────┴─────────────┐          │
           ▼                              ▼          │
   call request (waits)         urgent call (rings; budget, escalation)
           └──────────► Notification Routing ◄───────┘
                               │ user answers
                               ▼ call opens
             ┌─────────────────┴──────────────────────────┐
             ▼                                            ▼
   live responder (talker)                       thinking assistant (brain)
   brief summary as a conversation item          brief as its first prompt
             ▲                                            │ findings
             │ audio                                      ▼
   conductor: turn end, audio fan-out to talker + ASR, findings into the talker
             │
   ASR (brief identifiers as prompt) → domain correction → brain's transcript
             │
   decisions → read-back → OK → the conversation that raised the call
```

## Voice as a CommunicationChannel

The Voice Channel implements the `CommunicationChannel` trait from [Communication Channels](Communication-Channels.md):

| Capability         | Value                                                     |
| ------------------ | --------------------------------------------------------- |
| Rich content       | No (audio is inherently linear text)                      |
| Attachments        | No                                                        |
| Real-time          | Yes (real-time conversation mode)                         |
| Threading          | No (conversations are sequential)                         |
| Content formats    | "text" (transcribed/synthesized)                          |
| Max message length | one call; per-utterance bounds from the call's VAD policy |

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
    // The next corrected user turn of the active call (ASR → domain
    // correction, Voice-Transcription.md), or null when no call is open.
    return this.activeCall?.nextUserTurn(options?.timeout_ms) ?? null;
  }
}
```

## The Prepared Call

A prepared call has four parts: the call brief, the way the call is offered (a call request, or an
urgent call), the call, and the read-back of its decisions. The call itself runs on the
[Persistent Voice Call Contract](#persistent-voice-call-contract) with the two-layer orchestration
below.

**Who starts it.** An agent that needs the user on one situation. There are two kinds of call:

- **A call request** (not urgent). The Manager, or a session through the Manager, publishes a
  response-required notification through [Notification Routing](Notification-Routing.md). The user
  accepts it, defers it or declines it. The user's own "call me about the landing failure" also
  becomes a call request, which the Manager prepares.
- **An urgent call.** The Manager decides that a matter cannot wait for the user to look at the
  inbox, and rings the user now, without any prior request or approval from them. A session that
  thinks it needs one asks the Manager, and only the Manager decides
  ([Urgent Calls](#urgent-calls)).

For both kinds, the microphone opens only when the user answers. Answering is the consent; nothing
is captured before it ([WebUI And Desktop Voice Surfaces](#webui-and-desktop-voice-surfaces)).

**What context is prepared, and by whom.** The caller writes a **call brief** before the call is
offered ([The call brief](#the-call-brief)). For an urgent call the caller is always the Manager;
for a call request a session may draft it. The same brief goes to both layers:

- **The live responder** gets a summary of it as a conversation item, sent while the user is
  silent ([Live Responder Prompt Contract](#live-responder-prompt-contract)). It must fit the live
  responder's context budget, `[voice.call] talker_context_tokens`, whose default comes from the
  talker backend (for example, about 4000 tokens for MiniCPM-o 4.5 on a 24 GB GPU in the prototypes).
- **The thinking assistant** gets the full brief as its first prompt. This generalises the
  pre-fetched workspace facts, which took workspace questions from 29.3 / 33.7 s to 2.6 / 3.8 s
  with one model request and no tool call
  ([Manager Thinking Assistant Contract](#manager-thinking-assistant-contract)).

That a brief written for one situation covers most of that call's questions is still to be
measured.

**Which layers run.** The turn end (a VAD stop after `[voice.call] turn_end_silence_ms` of silence, 600 ms by default, with a semantic turn-end model as a
veto); the talker (the cascaded talker by default, [Real-Time Manager Call Orchestration](#real-time-manager-call-orchestration)); ASR with the brief's identifiers as its prompt, and domain
correction ([Voice Transcription](Voice-Transcription.md)), whose corrected transcript the thinking
assistant reads; the thinking assistant; and the conductor. The talker may answer from the brief,
in about 1-3 s, but must not state anything the brief does not contain: without a brief it
invented facts in 6 of 18 runs.

**What the user hears and sees.** The talker's replies; an urgent call opens with "why now" in one
sentence. The brief is shown as the call's context resource, with the transcript and the findings
alongside it. Before the call ends, every decision is read back and confirmed with OK
([Voice Read-Back](Voice-Read-Back.md)), because recognition still misses identifiers (recall
0.27 in the prototypes).

**How it ends.** The user hangs up, or the caller marks the situation decided. The confirmed
decisions, the open items and the transcript go to the conversation that raised the call, and
close its notification. An urgent call also records its outcome
([Urgent Calls → Records](#records)).

When the call ends, the thinking assistant writes the call's **verdict**, from the call and what it
knows (where the verdict is read back, as the call ends, before it closes:
[Voice-Read-Back.md → When a call's verdict is read back](Voice-Read-Back.md#what-is-read-back)): the question in plain words; the decision the user reached, in plain words and as the exact
option of the brief; the reasons the user gave; any conditions and follow-ups, with who acts; what
is still open; and its confidence that it understood the user (high, medium or low), citing the
turns that support it. The verdict is kept with the call's record. The hub keeps every call's record
(its outcome, duration, decisions, and verdicts with their states) in its own store, so it survives
a restart; the call history reads it ([WebUI-PRD.md → WCALL-AREQ7](WebUI-PRD.md#incoming-calls)).
Writing the verdict is the only thing the
assistant writes for the call, and it never writes into the workspace it reads. The verdict does not
act on anything. What acts on it depends on how much the user has delegated:

- by default, the user confirms the verdict, and only then does the Manager relay the decision to
  the conversation or session that raised the call, through its owning manager when there is one.
  A call request or urgent call names that conversation or session as its **origin**; on the
  user's confirm the hub posts the verdict into the origin conversation as a Manager turn, or hands
  it to the origin session's owning manager, and closes the call's notification. A call raised with
  no origin keeps its confirmed verdict in its record only;
- where the user has delegated the decision (a narrow standing authorization, as in the assistants'
  consent boundaries), the thinking assistant may record the decision as made and the Manager relays
  it. The verdict is then the decision record, and it is audit-logged as any intervention is.

_Approved 2026-11-26 by ZK (call-demo question 5, S5)._

_The origin of a call request or urgent call, the confirmed verdict posted back there as a Manager
turn, and the call records kept in the hub's own store: approved 2026-12-05 by ZK (call-surfaces q8)._

_From the voice prototypes' findings (`PoC/voice-mode/README.md`, "Findings (VMP-M11)") and the
operator's use cases of 2026-11-20; approved 2026-11-21 by ZK._

### The call brief

The caller writes the brief before the call is offered. It is a Markdown document stored as a call
context resource (`GET /api/v1/manager/call-requests/{requestId}/brief`), with these sections:
**In plain words** (what the call is about, why the decision matters to the user, what each option
of the first question means for the user, and the recommendation, all in everyday words with no
identifiers: no pull request, issue or ticket numbers, commit hashes or revisions, file names or
paths, task, milestone or question ids, configuration keys or host names); **Situation**; **Why now** (urgent calls only: the urgency reason and the cost of waiting);
**Questions** (the decisions the call is for, each with options and a recommendation); **Expected
questions** (optional: what the user is likely to ask, each with a short answer drawn from the
Facts, or "not known"); **Facts** (repositories and branches, files, identifiers, figures, links,
session and task ids); and **Not known**. Expected questions prepare quick answers; they do not
bound the call. The user may ask anything, and a question that needs more than the brief goes to
the thinking assistant ([Live Responder Prompt Contract](#live-responder-prompt-contract), the
delegation contract). _(Expected questions approved 2026-11-23 by ZK.)_ The live responder
receives a summary within its context limit as a conversation item; the thinking assistant
receives the whole brief in its first prompt. The brief's identifiers are the ASR prompt for the
call ([Voice Transcription](Voice-Transcription.md)). The live responder speaks from **In plain
words** first, and its summary item carries that section at its head, within the same limit; the
identifiers stay in the other sections, for the page, the notes, the ASR prompt and the user's own
questions. The brief writer applies the vocabulary rule: the plain words and the summary use the project's
own terms (its glossary's terms and its specs' names of components, requirements and milestones) as they
are, and name a requirement or milestone rather than giving its id ([Live Responder Prompt
Contract](#live-responder-prompt-contract)). _(Approved 2026-11-28 by ZK, call-demo question
17, B.)_ **In plain words** is optional in the VUC-C1 brief template until a run measures that
it does not lower the brief-alone coverage. _Approved 2026-11-26 by ZK (call-demo question 5, S1, S2)._

### Persistent Voice Call Contract

The real-time path is a persistent voice call, not a sequence of independent
voice memos. A caller opens one call session, streams audio chunks whenever the
user speaks, receives assistant audio events on the same logical session, and
keeps the session alive until either the user or the Manager Agent ends it.

Every call is offered as a call request or an urgent call ([The Prepared Call](#the-prepared-call), [Urgent Calls](#urgent-calls)). The user answers it on any surface that can carry the call:

- **Communication channels**: Slack, Telegram, Discord, or other adapters that
  support voice calls or voice-message streams.
- **Agent Harbor WebRTC bridge**: browser or native UI clients stream microphone
  audio to Harbor and receive the assistant's audio over the same call.
- **WebUI** and **desktop**: the call request's accept control, or the urgent
  call's answer control, opens the call; the microphone opens only then.

The transport contract is:

1. `open_call(source, context)` allocates a stable call id and binds it to the
   Manager Agent conversation state.
2. `push_audio_chunk(call_id, sequence, audio)` appends microphone audio to the
   call. Chunks are sequence-checked and sample-rate-stable within the call.
3. Streaming VAD proposes the end of an utterance once speech is followed by
   the configured silence, or at the max-duration limit. A semantic turn-end
   model may retract that end (a veto) while the user's turn could still
   continue. The reply may be generated from a provisional end, but none of
   its audio is played until the model confirms the end or the silence
   fallback ends the turn, so the reply a retraction cancels is never heard,
   however late the verdict comes. A retraction cancels that reply by its id
   and discards its audio and its text; nothing of it enters the
   conversation record. When the model holds the turn open, a silence
   fallback ends it.
4. Each closed utterance is sent through the shared voice pipeline: ASR, domain
   correction, first-turn leader stripping when required, artifact policy, and
   Manager Agent routing.
5. The live responder's audio is the assistant-audio event: a speech-to-speech
   talker's own audio
   ([Real-Time Manager Call Orchestration](#real-time-manager-call-orchestration)),
   with the text it reports recorded as the assistant's turn, or a text reply
   passed through the configured TTS backend. A decision the user makes is
   answered with a read-back event ([Voice Read-Back](Voice-Read-Back.md)), and
   recorded only after the user's OK.
6. The session emits an explicit terminal event with `user_requested`,
   `agent_completed`, `client_closed`, or later `idle_timeout` /
   `transport_lost` style reasons.

_Steps 3 and 5: from the voice prototypes' findings (SP2 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK. The call origins and step 5's read-back: approved 2026-11-21 by ZK. Step 3's rule that no reply audio plays before the end is confirmed: Proposed._

An accepted Manager wake does not start a call. A call starts from a call request, an urgent
call, or a voice app whose mode is `call`, once its trigger is verified
([Voice Apps](Voice-Apps.md)). What a wake phrase starts is specified in
[Voice Activation](Voice-Activation.md#always-on-listening). During a call, follow-up
utterances need no leader phrase, and the call ends on an end phrase ("end call", "hang
up", "goodbye", "that's all"), when the caller marks the situation decided, or by the idle
or maximum-duration policy. A whole, verified trigger of another voice app, heard on the
call's endpoint, pauses the call: its speech stops and its brain stops receiving audio until it
resumes ([Voice Apps → Nested triggers and task switching](Voice-Apps.md#nested-triggers-and-task-switching)).
An endpoint that carries a call must have working echo cancellation. During a child-audience
call, only the apps a parent listed can interrupt it. Every origin uses the same ASR/TTS backends
and artifact-retention policy.

_Voice-app calls, nested triggers and the child-session rule: approved 2026-11-27 and 2026-11-29
by ZK (voice-apps questions 2, 3 and 5, D6, D18, D19; relayed by voice-mgr)._

Initial implementation lives in `ah_voice::VoiceCallSession`. It is deliberately
transport-neutral: adapters push WAV chunks into the session and consume
`UserTurn`, `AssistantAudio`, and `Ended` events. WebRTC, Slack/Telegram voice
adapters, and the desktop always-on listener should be thin bridges around this
session rather than separate voice pipelines.

**The call engine of the product's calls.** A call answered on the WebUI, the
Agent Harbor app or the launcher runs on the **call engine**: a service that
implements the engine contract below, with the live talker and the thinking
assistant. Its reference implementation is the conductor of the voice prototypes
(`PoC/voice-mode/conductor`, `talker`, `brain`), on which the first calls were
taken (the engine as a contract: approved 2026-11-30 by ZK, specs-are-general audit). The hub reaches it at `[voice.call] engine_url`, one
WebSocket per call. It asks the engine to prepare the call with its brief when
the call starts ringing, relays the call's audio between the surface and the
engine after the answer, and turns the engine's events into the call's event
stream ([REST-Service/API.md](REST-Service/API.md#voice-input-tts-and-calls)).
The choice of talker is the engine's. The engine lists its talkers by id, its
default first, and prepares a call with the talker its `prepare` names, or else
its default; it accepts any id it lists. Which talkers it runs, and the models in
each, are the engine's configuration. Its built-in default is the cascaded
talker. A speech-to-speech talker is selectable per call for experiments and
marked experimental (the engine labels it so in its talker list); it is not the
built-in default
([Real-Time Manager Call Orchestration](#real-time-manager-call-orchestration)).
The hub's `prepare` names no talker, so every product call gets the engine's
default. _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._
The surfaces never reach the engine directly. The hub authenticates each
connection with a bearer token, which the engine checks in constant time; the
token is a server secret, set only in the environment (`AH_VOICE_ENGINE_TOKEN`,
from the dev-credentials), never in a configuration file. `AH_VOICE_ENGINE_URL`
may set `engine_url` the same way. Converging the engine with
`VoiceCallSession` (the Rust call core) is later work, and does not change the
hub's routes. _Operator's blessing of 2026-11-27: "My experience with the voice
calls so far is good enough, so I can officially bless them for inclusion in
the product"; the engine: approved 2026-11-27 by ZK (call-surfaces
question 1, D2); its bearer token: approved 2026-11-30 by ZK (call-surfaces q4)._

An engine runs **one call at a time**: it refuses another `prepare` as busy while a call is
staged, ringing or in progress. This is the engine's limit, not a promise of the product: a
speech-to-speech talker serves one conversation, and a GPU executor serves one call's models. A
later engine may lift it. The hub does not yet act on the refusal; the second call's ring stays
without a ready engine (`engineReady` false). _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

**The prepared opening.** The call's first words are made before it is answered.

- **When it is made.** While the call rings, the engine writes the opening's text from the brief, by
  the opening rule (who and what, why it matters, then the first question), and makes its speech. For
  an inbox voice mode call, a later item's opening is made while the item before it is discussed.
- **When it plays.** When the user answers, the opening plays at once. While it plays, the live
  responder's conversation takes up the brief with the opening as its own first turn, and the thinking
  assistant is primed with the brief, so the user's first reply continues from the opening.
- **If the user speaks over it,** what was heard of it is recorded, as for any interrupted reply.
- **The engine reports its state** with its warming state: `preparing`, `ready`, `failed` or `none`.
  An opening that failed, or is not ready, never holds up the answer: the call opens live, as it
  would without one.
- **A changed brief.** An opening made from a brief that changes before the opening is spoken (an
  inbox item re-briefed) is made again.
- **It is measured:** each call records the time from the answer to the first audible word, and
  whether the opening was prepared. The engine and the hub each measure it
  ([REST-Service/API.md](REST-Service/API.md#voice-input-tts-and-calls): `openingReady` on the ring,
  `first_audio` on the call's `timing`).

_Requested 2026-11-28 by ZK after window 4b; approved 2026-11-28 by ZK
(call-demo question 17, A, with call-surfaces' API.md lines as A2)._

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

A prepared call uses a two-layer agent shape, both layers primed with the same call brief
([The call brief](#the-call-brief)):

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
  A talker that reports that text only after it has generated all of its audio cannot have its
  words checked before the user hears them; MiniCPM-o is one (VUC-C9's nudging study). A check
  before speech needs a text reply passed through TTS. _Approved 2026-11-26 by ZK (S-1, G22)._
- The live responder may instead be a **cascaded talker**: a speech-to-text service, a chat model
  and a text-to-speech service in sequence (for example Whisper → Qwen → Kokoro), behind the same
  talker interface ([Realtime-Subset Talker Protocol](#realtime-subset-talker-protocol)): the same
  events, cancel and inserted items. Its text exists before its audio, so its words can be checked
  before the user hears them; the delegation contract relies on that. The cascaded talker is the
  engine's built-in **default talker of the product's calls**; a speech-to-speech talker is
  selectable per call for experiments, marked experimental, and is not the built-in default
  ([the call engine](#persistent-voice-call-contract)). Which models fill each stage is the
  engine's configuration. Why: in the operator's calls, the speech-to-speech talker's replies
  still had noticeable gaps, where the cascade's did not. _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._
- A **conductor** owns the microphone and speaker. It detects the end of the
  user's turn, sends the audio to the talker and to ASR at once, keeps one
  conversation record, gives the thinking assistant the user's words and
  what the talker said, and inserts findings into the talker's conversation.
- The thinking assistant never speaks to the user directly.

Why: on the operator's desktop under its everyday load, the talker's first
audible reply came 1.08-2.96 s (median) after the end of speech on every
measured path, while an agent session took 16-94 s to its first answer to a
workspace question without pre-fetched facts.

_From the voice prototypes' findings (SP1 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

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

#### Realtime-Subset Talker Protocol

The call engine drives every talker through one interface: a WebSocket session that speaks a subset
of the OpenAI Realtime API's events ([OpenAI Realtime API reference](https://platform.openai.com/docs/api-reference/realtime)),
the **Realtime subset**. A speech-to-speech talker, the cascaded talker and a hosted realtime
service are interchangeable behind it, so the engine does not change with the talker.

- **Client to talker:** `session.update`; `input_audio_buffer.append`, `input_audio_buffer.commit`
  and `input_audio_buffer.clear`; `conversation.item.create` (a `user`, `system` or `assistant`
  message with `input_text`); `conversation.item.truncate`; `response.create`; `response.cancel`.
- **Talker to client:** `session.created` and `session.updated`; `response.created`;
  `response.audio.delta` (PCM16); `response.audio_transcript.delta`; `response.done`; `error`.

Every talker meets this contract, and the implementation tests each talker against it:

1. **One event stream per reply:** started (`response.created`), then its audio and transcript
   deltas, then done (`response.done`).
2. **Cancel stops audio at once:** after `response.cancel` arrives, the talker sends no further
   audio of that reply, and the reply ends as cancelled.
3. **One response at a time:** a `response.create` while a response is running is refused with the
   error `conversation_already_has_active_response`, and the running response goes on.
4. **Items inserted mid-call reach the model:** a `system` item inserted during the call (a
   thinking assistant's finding, a screen update) is part of the conversation the next reply is
   generated from.
5. **The first audio delta is not starved:** when a talker trims a reply's leading silence, the
   reply's first audio delta still carries at least the talker's first-chunk length of sound
   (`first_chunk_secs`) after the trim, so playback does not stall right after it starts.

_Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

#### Live Responder Prompt Contract

Every live-manager call assembles a special voice-mode prompt. It is distinct
from the normal Manager Agent prompt because the spoken turn must finish quickly.
The prompt must contain:

- Active call id, source, user identity/channel identity, locale, configured
  consent policy, and audio/TTS backend ids.
- The call brief and the current task/project/session/page/channel snapshot
  summary, so the first answer does not require a tool call for critical
  context. Together they must fit the live responder's context limit, and the limit holds for
  the whole call, not only its start: the instructions, the brief's summary, the screen summary,
  the turns so far and the findings inserted, with room left for the reply. As the call grows,
  the oldest turns leave the conversation first; the brief's summary and the newest screen item
  stay. For a speech-to-speech talker, the brief's summary and the screen summary go in as
  conversation items while the user is silent and the talker idle, not in the
  instructions, where each 1000 tokens delayed the first reply by about 0.4 s in
  the prototypes. (MiniCPM-o 4.5 on a 24 GB GPU answered reliably with up to
  about 4000 tokens of context.) _(The limit over the whole call, and the oldest turns leaving
  first: Proposed.)_
- A latency-first response contract: keep the live responder's reasoning off or
  minimal where the backend supports it, answer quickly, usually with one short
  spoken response, avoid reading logs/code/tables aloud, and say when details
  will be placed in the UI or context file.
- A plain-voice contract: the live responder speaks as to a busy person who cannot see the brief.
  It says why the decision matters and what each option means for the user, from the brief's **In
  plain words**. It does not read out identifiers (pull request, issue or ticket numbers, commit
  hashes or revisions, file names or paths, task, milestone or question ids, configuration keys,
  host names). It says what each stands for instead, unless the user asks for the identifier
  itself; then it gives it exactly as the brief writes it. The implementation must test, on the
  staged call's fixtures, that the opening and the answers to the brief's questions name no
  identifier the user did not ask for. _Approved 2026-11-26 by ZK (call-demo question 5, S3 (i))._

  **The project's own terms are not identifiers.** The brief writer uses the terms of the project's
  glossary ([Glossary](Glossary.md)) and the names its specs give to components, requirements and
  milestones freely in the brief's plain words and in the live responder's summary, as they are, without
  swapping them for everyday words or explaining them ([The call brief](#the-call-brief)). A requirement or
  milestone is named, not given by its id (WCALL-AREQ3, M12): ids, like every identifier, stay out of
  speech. The live responder speaks the summary's words; its own prompt carries no vocabulary rule, since
  its context is limited. The thinking assistant's prompt carries the rule. The implementation must test
  that a glossary term the brief uses reaches the talker summary from the writer, and that the live
  responder's prompt does not grow. _Approved 2026-11-28 by ZK (call-demo question 17, B,
  names only, with his refinement: "the brief preparer should be given the instructions regarding the
  vocabulary use")._

- A clarification/fallback contract: only act on clear audio or text; when audio
  is unclear, partial, noisy, silent, or unintelligible, or the request is vague
  or incomplete, ask one brief clarification or fallback question before acting.
- A delegation contract: immediately assign any exploration, repository inspection, active
  task discovery, project/session discovery, or context gathering to asynchronous Manager
  Thinking Assistants instead of blocking the spoken turn. The live responder may answer
  from the call brief, including its Expected questions. The live responder's prompt carries
  the brief's Expected questions with their answers, within the talker's context budget (`talker_context_tokens`).
  Anything beyond the brief's Facts,
  or anything that needs analysis, research or verification, it hands to the thinking
  assistant. It may still say something at once:
  - **When the brief gives some evidence**, a tentative answer, clearly marked as one: "I
    think it failed on the clippy step, but let me check." It hands the question on all the
    same, and if the finding differs it corrects itself: "I checked: it was the test step,
    not clippy." From then on the finding stands in place of the brief's fact it contradicts:
    the live responder does not state the brief's version again in that call.
  - **When the brief gives no evidence**, only an acknowledgement in the caller's own voice: "Let me
    check." or "Let me think about this." The call is one mind to the user: the live responder never
    mentions a thinking assistant, another agent or handing a question on, and it tells a finding as
    its own.

  An acknowledgement that promises a check ("let me check", "let me think about this", "I'll come
  back to you") is a promise the call keeps. The thinking assistant answers every such turn: with
  what it found, or that it found nothing. When nothing comes back for it (no answer, no tool that
  can find it, or a failure), the live responder says so in the same voice, for example "I couldn't
  find that just now; let me come back to it after the call", and the question is recorded as open
  in the call's verdict (How it ends). The implementation must test, on the staged call's fixtures,
  that a promised check that finds nothing is followed up in speech and listed as open. _Approved 2026-11-26 by ZK (call-demo question 8, A, S3 (ii))._

  When the brief's **Not known** names the question, saying so and handing it on ("That isn't
  known yet; let me check") is the tentative answer. It may add the brief's related Facts, marked
  as tentative, and states nothing else as settled. _Approved 2026-11-26 by ZK (S-1, G21)._

  Either way, the answer follows when the finding arrives. A question the brief did not
  expect is normal, not a failure of the brief. A tentative answer rests only on the
  brief's Facts and never adds a fact of its own. An answer that an Expected question gives
  is an answer from the brief, not a tentative one, unless the Expected question itself says
  the answer is uncertain or "not known". Examples in the live responder's prompt show the
  form of an answer, not its content: their facts are placeholders that cannot be taken for
  the user's work, and the live responder never states an example's content as a fact. The live responder must not state facts
  about the user's work, repositories, tasks or sessions that are neither in the brief,
  nor elsewhere in its prompt, nor in a finding. An instruction in the prompt is not enough
  to meet this: the implementation must test it on spoken workspace questions, covering:
  - a question the brief answers;
  - one where the brief gives partial evidence: a tentative answer, then a correction when
    the finding differs;
  - one the brief does not cover: an acknowledgement only, with no stated fact.

  The call engine enforces this delegation contract; it does not rely on the talker following its
  prompt. Why: in the voice prototypes' studies, no talker prompt, decoding setting or
  constrained-answer form met the contract reliably, with either kind of talker. _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

  **How the engine checks it.** Before a sentence is spoken, a deterministic check holds it back
  when it states a literal figure, name or date that is in neither the brief, the rest of the
  prompt nor a finding. The check takes milliseconds. It does not catch a paraphrased claim yet,
  such as an invented cause or consequence: over 573 recorded sentences from both kinds of talker
  it held back nothing wrongly, and caught 1 of 10 invented claims. A speech-to-speech talker's
  text arrives after its audio, so the check cannot run before that talker speaks. The next step,
  aimed at the paraphrased claims, is to measure routing before the reply: when the brief does not
  cover the question, the engine itself says "Let me check". Its added time and its accuracy are
  measured first, and adopting it is a decision of its own.
  _Approved 2026-12-27 by the principles council (spoken facts check)._

  The tests check what the responder states, not whether it mentions the brief.
  _(A finding standing in place of the brief's fact it contradicts: Proposed.)_

  _(The rules on Expected-question answers and on prompt examples: approved 2026-11-24 by ZK, from VUC-C9. Expected questions carried in the prompt: approved
  2026-11-24 by ZK, from VUC-C9's re-run.)_

  _Approved 2026-11-24 by ZK._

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

- A decision contract: when the user decides one of the brief's questions, or
  anything that changes work, the live responder asks for the read-back and
  records the decision only after the user's OK.
- The live responder speaks first, within `[voice.call] opening_deadline_ms` (1000 ms by default) of the user answering or accepting, without
  waiting for the user to speak. The first reply has this shape, in plain words and naming no
  identifier:
  1. who is calling and what about, from the brief's **In plain words** (or its Situation), with no
     question in it;
  2. why it matters: for an urgent call, why it cannot wait, from **Why now**;
  3. the brief's first question;
  4. for an urgent call, the offer to decline: "If this can wait, say later."

  Speech from the user before the first reply has been heard, such as a "hello", does not cut it.
  The user's words are answered after it. The implementation records the time from the answer to
  the first audible sound of the reply, and tests on the staged call's fixtures that the opening
  names its subject before it asks. _Approved 2026-11-26 by ZK (call-demo question 8, A2, S3 (iii))._

_The snapshot and delegation items: from the voice prototypes' findings (SP3 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK. The call brief, the decision contract and the urgent-call reply: approved 2026-11-21 by ZK. The responder speaking first, and the accepted call request's first reply: approved 2026-11-25 by ZK (VUC-D1 G1)._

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

Each assistant's first prompt carries the call brief in full and at least the
workspace's repositories and the branch each is on, gathered before the call is
offered. In the voice prototypes pre-fetched workspace facts took a workspace
question from a median of 29.3 s ("which branch is the platform repo on") and
33.7 s ("which repositories are in this workspace") to 2.6 s and 3.8 s: one
model request and no tool call, where without the facts the agent made 2-15
model requests and 2-23 tool calls. How far a brief prepared for the call's
situation extends this to the call's own questions is to be measured (the
brief: approved 2026-11-21 by ZK).

A finding is delivered to the user as soon as the user is not speaking. It
must not wait long behind a reply that only holds the turn: a holding reply
is limited to one short sentence, so the finding follows it quickly and
nothing is cut off (decided 2026-11-17 by ZK). In the
prototypes, with pre-fetched facts, findings were ready 2.3-3.9 s after the
end of speech and heard 4.7-19.9 s after it, because they waited for the
talker's own reply to end.

☐ A finding belongs to the call, the responder's conversation and the question it
answers, and it is delivered only into that conversation. When the conversation
ends, its page navigates away or its provider account changes while a finding
waits, the finding is dropped and shown on the call's page as not delivered. A
finding for a question that the user has moved past is offered once and isn't
spoken over the new question. Workspace facts reach a third-party responder only
when the workspace's policy allows prompts to that provider. _Design choice, 2026-12-23._

A finding is heard, not read. The assistant phrases it in plain words, saying what it means for the
decision and why it matters rather than the identifiers behind it. It names a pull request or issue
number, a commit hash or revision, a file name or path, a task, milestone or question id, a
configuration key or a host name only when the user asked for that identifier. The live responder
tells a finding as its own: the call is one mind to the user, and speech never refers to a thinking
assistant or any other agent. A voice app may declare characters
([Voice Apps → Characters](Voice-Apps.md#characters)): each talker segment is then tagged with one
character and spoken in its voice. The characters are voices of that one mind, and none of them
refers to a thinking assistant or any agent either (approved 2026-11-27 by ZK,
voice-apps question 2). The page may show each request to the assistant and its outcome as it
happens (asked, then a finding, nothing to add, or a failure, with how long it took). _Approved 2026-11-26 by ZK (call-demo question 5, S4)._

Assistants run as agent sessions that Agent Harbor starts through its ACP
server, with the same account selection as any other session
([ACP.md](ACP.md), "Credentials").

_From the voice prototypes' findings (SP4 in `PoC/voice-mode/findings-spec-proposals.md`); approved 2026-11-17 by ZK._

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
- Gaze context, when the user's front-end has a gaze source and the user opted
  in ([Eye Tracking](Eye-Tracking.md)).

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
POST /api/v1/manager/call-requests                     # brief + questions; returns a request id
GET  /api/v1/manager/call-requests/{requestId}/brief   # the brief as a context resource
POST /api/v1/manager/call-requests/{requestId}/accept  # opens the call
POST /api/v1/manager/call-requests/{requestId}/decline # with optional "later"
POST /api/v1/manager/urgent-call-proposals             # a session proposes; the Manager decides
POST /api/v1/manager/urgent-calls                      # Manager only; reason, urgency, brief; refused over budget
POST /api/v1/manager/urgent-calls/{callId}/respond     # answer | decline | later | text_me
POST /api/v1/manager/urgent-calls/{callId}/mark        # the user's "was this urgent?" yes | no
GET  /api/v1/manager/urgent-calls?since=…              # the call records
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
- `brief`: the call brief's resource URI, who wrote it, and when; for an urgent
  call, its reason and urgency.

### WebUI And Desktop Voice Surfaces

The WebUI must expose:

- An incoming call request, showing who asks and the brief's situation and
  questions, with Accept, Later and Decline.
- An incoming urgent call, ringing, showing the reason and "Why now" first, with
  Answer, Decline, Later and Text me instead; while it rings, nothing is
  captured.
- The brief as a panel for the whole call.
- During the call, the activation modes of
  [Voice Activation](Voice-Activation.md#activation-modes) (push-to-talk,
  hold-to-talk, open microphone), chosen by the user, with the recording state
  always visible.
- The call history: call requests and urgent calls, with each urgent call's
  reason, outcome and the "was this urgent?" mark.
- TTS engine and voice selection, including local engines, browser/web-interface
  engines, and optional official API engines.
- Call state: idle, connecting, listening, user speaking, thinking, assistant
  speaking, interrupted, reconnecting, ended, and error.
- Transcript and assistant-report surfaces that separate live spoken content
  from background assistant findings.
- Consent prompts for mutating interventions and for using page/channel/desktop
  context outside read-only summaries.
- One ring per user, on every open tab and device, ended everywhere by the
  first answer, decline, "Later" or "Text me instead"
  ([WebUI-PRD.md → WCALL-AREQ2](WebUI-PRD.md#wcall-areq2-one-ring-per-user-the-first-answer-stops-it-everywhere-statusproposed)).
- The verdict review after a call: Confirm, Edit or Discard; nothing is
  relayed before Confirm
  ([WebUI-PRD.md → WCALL-AREQ5](WebUI-PRD.md#wcall-areq5-after-the-call-the-verdict-is-reviewed-statusproposed)).
- The inbox voice mode's toggle, "Inbox by voice", which starts and ends it
  ([WebUI-PRD.md → WCALL-AREQ6](WebUI-PRD.md#wcall-areq6-inbox-by-voice-turns-the-inbox-voice-mode-on-and-off-statusproposed)).

_The last three items: approved 2026-11-27 by ZK (call-surfaces
question 1)._

Browser microphone capture must use secure contexts and explicit user
permission as required by `getUserMedia`
([MDN getUserMedia](https://developer.mozilla.org/docs/Web/API/MediaDevices/getUserMedia)).
Screen/window context capture must use a separate user activation and cannot
assume persistent permission
([MDN getDisplayMedia](https://developer.mozilla.org/en-US/docs/Web/API/MediaDevices/getDisplayMedia)).
The read-back of decisions uses the read-back display of
[Voice Read-Back](Voice-Read-Back.md).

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
  - Prompt snapshot tests cover WebUI, Telegram, desktop push-to-talk, an
    accepted call request and an answered urgent call.
  - Prompt tests assert brief-response, low/deep-reasoning controls where
    supported, delegation, interruption, and consent clauses.
  - Call-state serialization tests cover reconnect, interruption, and end
    reasons.
  - Prompt tests assert that the call brief's summary is present as a
    conversation item and within the live responder's context limit, and that
    the brief is the thinking assistant's first prompt.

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
  push/hold-to-talk, and a call opened from an accepted call request or an
  answered urgent call.
- Support barge-in, reconnect, idle timeout, maximum duration, and explicit hang
  up.
- Tests:
  - Streaming REST/WebSocket fixture tests cover chunk ordering, duplicate
    chunks, reconnect, and terminal events.
  - Persistent-call regression tests prove follow-up utterances in a call opened
    from an accepted call request or an answered urgent call do not need the
    leader phrase.
  - Local ASR/TTS and browser/official-backend fixture tests prove backend
    selection does not change call semantics.

Milestone VMC5 - WebUI And Desktop Surfaces:

- Add WebUI controls for push-to-talk, hold-to-talk, TTS engine/voice
  selection, transcript, assistant findings, and call state.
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
  - E2E desktop call: the desktop answers an urgent call, desktop context is
    disclosed, screen capture requires explicit activation, and hang-up ends the
    session.
  - E2E intervention: assistant proposes pausing a task, live responder asks for
    consent, user approves, orchestration API applies the change, and the audit
    log links it to the call.

Milestone VMC7 - Call Requests And Briefs:

- An agent publishes a call request with a brief through Notification Routing;
  the user accepts, defers or declines; the microphone opens only on accept.
- Tests: a declined or unanswered request never opens capture; an accepted one
  opens a call whose prompts carry the brief; a decision is recorded only after
  its read-back is confirmed, and reaches the conversation that raised the call.

Milestone VMC8 - Urgent Calls:

- The Manager places an urgent call with a reason from the closed list and a
  brief with **Why now**; a session can only propose one.
- It rings the user's reach order one target at a time (the screen they are
  at, their phone, their chat channel), honours quiet hours below
  `override_for`, and ends as a call request plus a text brief when
  unanswered.
- Tests: a session's direct urgent call is refused; a call without a listed
  reason is refused; a storm fixture of 20 urgent proposals in an hour rings at
  most `max_per_hour`; a declined situation does not ring again within the
  cooldown unless raised to Critical; a decline on any sink retracts every other
  delivery within one second; no capture opens before an answer; every call
  leaves a record with reason, sinks tried, outcome and the optional mark.

_VMC1 and VMC4's changes, VMC7 and VMC8: approved 2026-11-21 by ZK. VMC1's
wake-source list, VMC5's controls and VMC6's desktop case: approved 2026-11-22 by ZK._

This section is a planning contract. It does not claim that the real-time
Manager call implementation is complete.

## Urgent Calls

An urgent call is a prepared call that the Manager places on its own initiative, without a request
or approval from the user, because waiting for the user to read the inbox would cost more than
interrupting them. Urgent calls are rare by design: the Manager must name a reason from a closed
list, every urgent call is recorded with its outcome, a budget limits how often the user is rung,
and the user can always decline.

Notification Routing provides the delivery: the `Urgency` levels, the presence-aware reach order
that rings one target at a time in the order the user set (Critical included, with shorter
timeouts), failover chains, the first response retracting every other notified target, and quiet
hours with `override_for`
([Notification-Routing.md](Notification-Routing.md),
[Communication-Channels.md](Communication-Channels.md) `[communication.quiet_hours]`). The
budget below is the Voice Channel's own: the router has no rate limit on notifications to the user.

_Approved 2026-11-21 by ZK, carrying out the operator's direction of 2026-11-20 that
an agent may call the user without prior approval when a matter is urgent enough._

_Ringing in turn approved 2026-11-27 by ZK (notif-routing questions 1–2)._

### What counts as urgent

A matter is urgent when the expected cost of waiting until the user next sees the inbox is greater
than the cost of interrupting them. The Manager must name one reason from this closed list:

| Reason               | Example                                                                                                            | Urgency            |
| -------------------- | ------------------------------------------------------------------------------------------------------------------ | ------------------ |
| `irreversible_soon`  | an action that cannot be undone is about to run or has started: a force-push, a deletion, a publication, a payment | Critical           |
| `security_or_secret` | a leaked credential, a policy violation (`PolicyViolationAlert`), an account flagged                               | Critical           |
| `production_impact`  | a live service or a release is failing, or a user-facing outage                                                    | Critical           |
| `spend_running`      | money or quota is being spent while blocked, at a rate ([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md))    | High               |
| `fleet_blocked`      | several sessions, or a whole plan, are blocked on one decision only the user can make                              | High               |
| `deadline_at_risk`   | a deadline the user set will be missed if the decision waits for the next inbox check                              | High               |
| `asked_to_be_called` | the user asked to be called for this class of event ("call me if the landing fails")                               | as the user set it |

These are **not** urgent: one session blocked on a question; a review that is ready; a failure
that is reported and harms nothing while it waits; a question that a call request could carry.
Those become call requests or ordinary notifications.

### Who decides

The Manager only. A session, a delegated agent or an automation that thinks it needs an urgent call
publishes an `UrgentCallProposal` to the Manager, carrying its reason and a draft brief. The
Manager accepts it, writing the final brief and its **Why now**; downgrades it to a call request;
or answers the session itself. No other agent can ring the user.

### How the call reaches the user

1. The call is published as a notification of kind `UrgentCall`, with `urgency` High or Critical
   and `expect_response` set. Its responses are `answer`, `decline`, `later(time)` and `text_me`.
2. **Ring:** it is delivered through the presence-aware sink's reach order
   ([Notification-Routing.md](Notification-Routing.md) § Presence-Aware Resolution), which rings
   one target at a time in the order the user set in their preferences. The default order is the
   screen the user is at (the one Agent Harbor client the presence tracker counts the user at,
   within its input window ([Notification Routing → Whereabouts](Notification-Routing.md#whereabouts)): the desktop launcher's incoming-call overlay, the desktop app, the WebUI, or the PWA
   in the foreground); then the phone (the Agent Harbor app as a real incoming call, else the PWA
   as a push notification whose tap opens the call); then the chat channel the user last wrote
   from (Telegram, Slack, …), as a message with the plain situation and an **Open the call** link.
3. **Escalation:** each target rings for its own timeout (by default `ring_timeout_s`, 45 s)
   before the next is tried, and a target that is not available (no screen, no app or PWA, no
   channel) is skipped at once. A Critical call walks the same order with `critical_ring_timeout_s` (20 s by default) per target instead
   of ringing everything at once. Earlier targets stay answerable, and the first answer or decline
   on any of them retracts every other notified target within 1 s. After the last target, the
   route's failover chain continues, up to `max_escalations` (default 2).
   _"At the screen" by the presence tracker, and the Critical timeout as an option: approved
   2026-11-30 by ZK (specs-are-general audit)._
4. **Quiet hours:** only urgency at or above `override_for` rings during quiet hours, which is
   Critical by default. A High call waits for the end of quiet hours as a call request.
5. **End of the chain:** an unanswered call becomes a call request in the inbox, and the brief is
   sent as a text message on the user's preferred channel.

### The user can always decline

Every ring offers Decline, Later and "Text me instead". Declining needs no reason, ends the
escalation at once, and has no effect other than the cooldown below. `[voice.call] urgent_calls =
"off"` turns urgent calls into call requests entirely, and `"critical_only"` allows only Critical
ones. Neither setting can make a call open the microphone without an answer.

### Records

Every urgent call is recorded as its notification plus a call record holding: the reason, the
urgency and the brief; who proposed it and that the Manager decided it; the sinks tried, with their
timings; the outcome (answered, declined, later, text, or unanswered); the call's duration and
decisions; and the user's optional **"was this urgent?"** mark (yes or no), asked once after the
call. The WebUI's call history lists urgent calls apart from call requests, with these fields.

A call keeps the user's audio only while `[voice.collection] enabled` is on, under
[Voice Transcription → Real-Use Data Collection](Voice-Transcription.md#real-use-data-collection); otherwise its record has
the transcript, the decisions and the verdict, and no audio. _Approved 2026-11-30 by ZK
(call-surfaces q4)._

☐ A hosted server keeps the call records as a request-signed tenant relation
([Hosted-Tenant-Isolation.md → Call records](Hosted-Tenant-Isolation.md#-planned-call-records)).
_Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 2: request-signed)._

### Rate limits

- **Per situation:** at most one urgent call per situation, keyed by the notification's
  `correlation_id`. After a decline or "Later", none for `cooldown_after_decline_min` unless the
  situation's urgency rises to Critical, or its reason changes.
- **Per period:** at most `max_per_hour` and `max_per_day` urgent calls, counted across all
  situations.
- **Over budget:** the call becomes a call request, and the Manager's next report says that the
  budget held it back.
- **Learning from the marks:** a reason class marked "not urgent" `mark_learning_count` times
  (2 by default) within `mark_learning_days` (7 by default) needs Critical urgency to ring for the
  next `mark_learning_days`.

The defaults are in [Configuration](#configuration) (2 per hour, 4 per day, a 240-minute cooldown,
a 45-second ring). The defaults are initial values, to be tuned from the call records.

## The Inbox Voice Mode

The user may enter an **inbox voice mode** on any voice surface, for example on a phone with
headphones while away from a screen. While the mode is on, the Manager takes the user through
pending inbox items one at a time, by inbox priority
([Inbox Prioritization](Inbox-Prioritization.md)): for each, it states the item in plain words, discusses
it, and asks for the decision. The user may skip an item, go back, or end at any time; turning the
mode off ends it at once, mid-item included. Nothing else turns an inbox item into a call: no
session or manager starts one on its own.

**Briefs.** Each item's brief is written by the Manager the way it processes any inbox item, by an
event fork seeded from its journal ([Manager Agent → FM-AREQ25](Manager-Agent.md)), into the
template of [The call brief](#the-call-brief), plain words first. The brief for the next item is
prepared while the current one is discussed, so moving on does not wait for it. A brief states
when its snapshot of the item was taken; an item whose question or state changed since then is
re-briefed before it is discussed.

**The hub asks for each brief by
a Manager event**, `inbox_item_brief_needed`
([Manager-Agent.md → FM-AREQ25](Manager-Agent.md#fm-areq25-events-are-processed-by-short-lived-event-forks-seeded-from-the-journal-how-long-a-fork-lives-is-a-knob---loop-smart)):
for the first item when the mode starts, and for the next item each time an item becomes current.
The voice side reads the brief as it reads a call request's
(`GET /api/v1/manager/inbox-items/{itemId}/brief`). **When no brief is in time** (no Manager is
configured, or the item becomes current before its brief is written), the call opens the item
from the item's own summary and says so first: "The Manager hasn't briefed this one yet; here is
what the item says." Nothing passes the item's summary off as the Manager's brief, on the page or
aloud. The hub passes each brief to the call engine as it is written, so an item opens with its
brief whenever the brief is written before the item becomes current; an item already opened from its
summary stays on it. _Approved 2026-12-17 by ZK (inbox voice brief event and toggle)._

**The thinking assistant** for an item reads the item's session workspace from a read-only
snapshot taken for the call, never the live workspace: no write access, no git operation or build,
and none of the session's processes.

**After each item, or after the mode ends.** Each item's verdict (How it ends) is kept and
reviewed where the user set it (`verdict_review`): after each item, before the next one opens
(`per_item`), or all together after the mode ends (`at_end`), all at once or one by one. How it
is reviewed depends on the surface ([The verdict, by surface](#the-verdict-by-surface)). Nothing
is written to the Manager journal and nothing is relayed while the mode is on, even for a verdict
confirmed during it. After the mode ends, the Manager relays each confirmed decision to its
session through the session's owning manager, as an ordinary answer to its question, and
journals it. A verdict left unconfirmed stays an inbox item, "A verdict to confirm".

**Between items** (the working design): each item gets a fresh live-responder conversation and a
fresh thinking-assistant session. The new item opens with a short "so far" summary (the items done,
their decisions, the open ones), so the call goes on rather than restarting; the thinking assistant
may read the earlier items' full transcripts on demand but is not primed with them; and the next
item's context (its brief and the summary) is prefilled while the current one is discussed.

**Open question:** one long call through all the items against this reset per item. One long call is
continuous but keeps earlier items in context, where their facts can leak into later answers. The
reset keeps each item's facts apart at the cost of a seam. An experiment settles it: the same three
real waiting items, with their managers' agreement, run both ways in random order, first on fixtures
and then with the user, measuring cross-item leaks (facts of another item stated in this one), the
seam (from the last word of one item to the first word of the next) and the user's 1-5 rating.

**The phone surface:** the first one is the hub's WebUI on the phone, over the hub's HTTPS. No other
spec covers a phone voice surface yet (an open issue).

_Approved 2026-11-26 by ZK (call-demo question 8, B)._

### The verdict, by surface

The surface the call is on decides how a verdict is reviewed, from its declared capabilities
([Surface capabilities](#surface-capabilities)):

| Surface                                                              | The verdict is                                                                                                                                                                                                                                                            |
| -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| No screen (a headset, a voice endpoint, a phone with its screen off) | read back and answered by voice ([Voice-Read-Back.md → What Is Read Back](Voice-Read-Back.md#what-is-read-back))                                                                                                                                                          |
| A small screen (a phone)                                             | shown as a card; spoken only with `read_back_verdicts = "always"`                                                                                                                                                                                                         |
| A desktop screen                                                     | the verdict review of [WebUI-PRD.md → WCALL-AREQ5](WebUI-PRD.md#wcall-areq5-after-the-call-the-verdict-is-reviewed-statusproposed)                                                                                                                                        |
| A large screen, or a companion display                               | shown as a large card ([WebUI-PRD.md → WCALL-AREQ9](WebUI-PRD.md#wcall-areq9-a-large-screen-mode-readable-across-the-room-statusproposed)) **and** read back, since the user may be across the room; answered by voice, the remote or the keyboard, whichever comes first |

A verdict confirmed on any surface is confirmed everywhere, and the other surfaces show it as
done.

A **shared** surface (one that someone other than the user may operate) confirms a verdict only
as the companion display of a call the user is in: the display acts with the call's authority,
each confirm is also read back on the call's audio ("Confirmed: …"), and Undo stays for 10 s.
Outside a call, a shared surface shows verdicts but does not confirm them.

### Moving between items

Who moves from one item to the next is the user's choice (`advance`):

- **`auto`:** after an item's verdict is confirmed, or kept for review with
  `verdict_review = "at_end"`, Agent Harbor says "Next, item 3 of 5: <title>" and opens it after
  3 s. "Wait" or "hold on" within those 3 s keeps the current item.
- **`command`:** the item changes only on the user's command.
- **`both`:** either; a command never waits for the 3 s.

The commands, in any mode:

| Command | Spoken                                | Remote or keyboard                   |
| ------- | ------------------------------------- | ------------------------------------ |
| next    | "next item", "move on", "next"        | the **Next** button; Page Down       |
| back    | "go back", "previous item"            | the **Back to item** button; Page Up |
| skip    | "skip", "skip this one"               | the **Skip** button                  |
| end     | "end", "stop the inbox", "that's all" | the inbox voice mode toggle; Hang up |

- A spoken command counts only when the whole utterance is the command and polite fillers, as
  OK does ([Voice-Read-Back.md → Answering a Read-Back](Voice-Read-Back.md#answering-a-read-back));
  "next, but tell Alice first" goes to the conversation.
- While a verdict read-back is pending, "next" is asked about: "Confirm, change or discard this
  one first?". "Skip" leaves the item waiting, with no verdict.
- ☐ "Back" to an item whose verdict was confirmed reopens the item's discussion. The confirmed
  verdict stands, since it may already be relayed. A new verdict written for the item is reviewed
  as a change to it ("Change the decision to …?"), and once confirmed it is relayed as the user's
  revision of the first.
- ☐ A decision the user delegated is read back once, as "Recorded: <the decision>", with no
  question. "Undo" within 10 s takes it back, and the Manager relays it only after those 10 s. A
  surface with a screen shows it as "Recorded as decided" (WCALL-AREQ5), with Undo for the same
  10 s.
  _These two: approved 2026-12-12 by ZK (call-demo's read-back questions)._

### Surface capabilities

Every client that rings, holds or shows a call declares a **surface** when it subscribes to the
ring stream and in every response it gives
([REST-Service/API.md](REST-Service/API.md#voice-input-tts-and-calls)):

```json
{
  "id": "…",
  "label": "…",
  "kind": "browser | app | pwa | endpoint",
  "mic": false,
  "speaker": true,
  "screen": "none | small | desktop | large",
  "inputs": ["dpad", "pointer"],
  "shared": true
}
```

- `inputs` lists any of `keyboard`, `pointer`, `touch`, `dpad` and `voice`.
- `shared` marks a device that someone other than the user may operate, such as a voice endpoint
  in a shared room or a TV.
- The WebUI fills in the surface from the browser: `screen = "small"` below 600 CSS px wide,
  `"desktop"` otherwise, and `"large"` in large-screen mode; `mic` from whether a microphone can
  be asked for. The user can name and correct each surface in Settings → Calls.
- ✓ In the WebUI each tab is a surface of its own. Its id lasts as long as the tab, a reload
  included, so one browser's tabs show each other "Answered on <surface>". Its label is the
  browser's: **This device's name**, shared by all of its tabs. _Approved 2026-12-09 by ZK (call-surfaces open decisions of 2026-12-08, item 6)._
- A voice endpoint ([Voice-Apps.md → Voice Endpoints](Voice-Apps.md#voice-endpoints)) declares the same object at
  pairing. The installed phone app (the PWA) declares `small`, `touch`, `mic` and `speaker`, and
  reports `screen = "none"` while its page is hidden.

A surface without `mic` cannot carry a call's audio. Answering on it, or turning on the inbox
voice mode on it, asks which of the user's surfaces with `mic` and `speaker` carries the audio
("On your phone, or on <another surface's label>?"). That surface rings and answers. The first
surface then becomes the call's **companion display**: it shows the call and its verdicts, and its
inputs act on them as the audio surface's would.

The hub keeps each surface's latest declaration, and uses it to choose the verdict flow, to list
the targets of **Show on…** (WCALL-AREQ9) and to find the surface that carries a companion
display's audio.

✓ A surface is **online** while at least one page is subscribed to the user's ring stream as it
(`?surface=<id>`). The hub counts those subscriptions as they open and close, so a closed tab is
offline at once, and a hub restart starts every surface offline until its pages reconnect. The last
seen time says when a surface last subscribed; it cannot say whether it still is, so it is not used
for this. **Show on…** lists only online surfaces, since only an open page receives the call.
_Approved 2026-12-12 by ZK (online surfaces)._

☐ A page that cannot subscribe, the display-only page of an older TV browser, polls the hub for
the call shown on its surface instead (`GET /voice/surfaces/{surfaceId}/display`,
[WebUI-PRD.md → WCALL-AREQ9](WebUI-PRD.md#wcall-areq9-a-large-screen-mode-readable-across-the-room-statusproposed)).
Each poll counts its surface online for 10 s, five times its 2 s interval, so a TV that stops
polling is offline within 10 s. _Approved 2026-12-17 by ZK (old-TV display page): an
addition to the online surfaces approved the same day, so that Show on… reaches a polling TV._

_The three subsections above, the review paragraph of The Inbox Voice Mode and
`[voice.inbox_mode]`: approved 2026-11-30 by ZK (call-surfaces q4)._

## Configuration

```toml
[voice]
enabled = false

[voice.realtime]
vad_threshold = 0.5
silence_timeout_ms = 2000

[voice.call]
accept_call_requests = "ask"          # "ask" | "off"
urgent_calls = "on"                   # "on" | "critical_only" | "off" (off: urgent calls become call requests)
ring_timeout_s = 45                   # initial value; to be tuned from the call records
critical_ring_timeout_s = 20          # per target, for a Critical call
mark_learning_count = 2               # "not urgent" marks of one reason class ...
mark_learning_days = 7                # ... within this many days make it need Critical, for as long
first_reply_budget_s = 3              # the live responder's first audible reply
opening_deadline_ms = 1000            # the prepared opening, after the user answers
turn_end_silence_ms = 600             # a call's VAD turn end; dictation uses [voice.realtime]
talker_context_tokens = 0             # 0: the talker backend's own budget (about 4000 for MiniCPM-o 4.5)
max_per_hour = 2                      # initial value
max_per_day = 4                       # initial value
cooldown_after_decline_min = 240      # initial value; Critical overrides
engine_url = ""                       # the call engine's WebSocket, e.g. "ws://127.0.0.1:8790/engine"; empty: calls cannot be answered here

[voice.inbox_mode]
advance = "both"                      # "auto" | "command" | "both" (Moving between items)
verdict_review = "per_item"           # "per_item" | "at_end"
read_back_verdicts = "by_surface"     # "by_surface" (The verdict, by surface) | "always" | "never" (never: only where there is no screen)
```

_The keys from `critical_ring_timeout_s` to `talker_context_tokens`, and a call's turn end as its
own key (600 ms, apart from dictation's `silence_timeout_ms`): approved 2026-11-30 by ZK
(specs-are-general audit)._

Transcription and correction settings are in
[Voice Transcription](Voice-Transcription.md#configuration); read-back in
[Voice Read-Back](Voice-Read-Back.md#configuration); TTS in
[Voice Backend System → Configuration Shape](Voice-Backend-System.md#configuration-shape);
memo settings in [Communication Channels](Communication-Channels.md#voice-channel);
the desktop listener's in [Configuration.md → `[voice.desktop]`](Configuration.md)
and [Voice Activation → Configuration](Voice-Activation.md#configuration);
quiet hours in [Communication Channels](Communication-Channels.md)
(`[communication.quiet_hours]`).

## Cross-References

- [Communication Channels](Communication-Channels.md) — the abstract channel framework this implements
- [Semantic Index](Semantic-Index.md) — vocabulary for the ASR prompt and correction, via Voice Transcription
- [Manager Agent](Manager-Agent.md) — receives parsed voice input and sends voice responses
- [Agent Memory](Agent-Memory.md) — voice memos can create memory entries directly
- [Notification Routing](Notification-Routing.md) — call requests, urgent-call delivery, escalation
- [Spend Circuit Breakers](Spend-Circuit-Breakers.md) — the `spend_running` reason
- [Voice Activation](Voice-Activation.md), [Voice Transcription](Voice-Transcription.md), [Voice Read-Back](Voice-Read-Back.md), [Voice Dictation Intents](Voice-Dictation-Intents.md), [Voice Backend System](Voice-Backend-System.md)
- [Eye Tracking](Eye-Tracking.md) — gaze context
