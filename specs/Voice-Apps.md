---
title: Voice Apps
status: Draft
last_updated: 2026-11-27
---

# Voice Apps

<!-- cspell:words пансион Банско VAD TitaNet earcon BgTTS Nemotron Shieldstral добре започваме играта край часа screenless unpairing Unpairing RSSI OLED Kodi Onkyo ISCP SSAP eiscp Integra SSDP Dbfs -->

> **Status:** ☐ Planned, not implemented. Approved by ZK: the model, the trigger pipeline, speaker
> gating, voice endpoints, Extension packaging with a setup prompt, characters and child audiences
> (2026-11-27, voice-apps q2: D1–D3, D5–D7, D11, D13–D17); the authority levels (D10), nested
> triggers (D18) and endpoint health (2026-11-27, voice-apps q5); where a phone's endpoint mode lives
> (D9, 2026-11-27, mobile-pwa q2); the child-session exception (D19) and the desktop's always-on
> Manager wake (D4) (2026-11-29, voice-apps q3); the general display takeover, spoken lines,
> [Endpoint configuration](#endpoint-configuration) and the endpoint's surface object (2026-11-30).
> The implementation plan is [2026-11-27-Voice-Apps](../milestones/2026-11-27-Voice-Apps.milestones.org).

## Summary

A **voice app** is a named entry point into a voice session: a spoken trigger, once verified,
starts a dictation or a call under the app's own execution profile, prompt, voices and authority.
A Manager's name is one kind of voice app; a family game, a home assistant or a research helper are
others. Voice apps are packaged as [Extensions](Extensions.md), may carry a setup prompt that an
agent carries out after the user approves its plan, and are heard by **voice endpoints**: devices
paired with the user's hub that have a microphone and sound output, and optionally a screen.

Everything an always-on microphone hears is **ambient** input and never carries the user's full
authority, because voices are easily spoofed; only a mode the user explicitly starts on a trusted
device is **explicit**.

## Goals

- One model for every spoken entry point: Manager names and app triggers alike.
- A trigger may be an ordinary word spoken mid-sentence, because a verifier, not the word, decides.
- Audio leaves an endpoint only after a spotter hit, and is discarded unless the trigger is
  confirmed. The one exception is an endpoint too slow for a spotter, which the user puts in
  [VAD-forward mode](#endpoints-too-slow-for-a-spotter).
- Ambient input is always restricted; anything more needs the user's deliberate act on a trusted
  device.
- Voice apps reuse [Execution Profiles](Execution-Profiles.md),
  [Trigger Bindings](Trigger-Bindings.md), [Inbound Agent Policies](Inbound-Agent-Policies.md) and
  [Extensions](Extensions.md) rather than a parallel system.
- An app for children is held to protections the product enforces, not its prompt.

## Non-Goals

- A built-in general-purpose voice assistant. What a voice session can do comes from the voice apps
  the user installs and the workspaces and tools they are given; Agent Harbor ships the channel, not
  the assistant.
- Authentication by voice. A speaker gate is a signal, never authentication.
- Microphone capture on platforms that do not allow third-party apps to capture audio (see
  [webOS TVs](#webos-tvs)).

## Voice Apps

A voice app declares:

- **triggers:** one or more spoken phrases, each with its language and its kind
  ([Trigger kinds](#trigger-kinds));
- **a verifier:** how a detected trigger is confirmed ([The verifier](#the-verifier));
- **a mode:**
  - `dictation`: the utterance is transcribed, read back and delivered, as in
    [Voice Dictation Intents](Voice-Dictation-Intents.md);
  - `call`: a call opens with a talker and a brain, as in
    [Voice Channel → Persistent Voice Call Contract](Voice-Channel.md#persistent-voice-call-contract);
- **an execution profile:** an [Execution Profile](Execution-Profiles.md) name, which holds the
  executor, the sandbox profile, the workspace and repositories, the tools, the capabilities, the
  credential references and the budget, and **names the brain's agent and model**;
- **its backends:** the provider of every other leg of the session (the STT, the talker's LLM, the
  TTS), each named explicitly ([Backends](#backends));
- **a prompt:** a file reference for the session's system prompt (for a call, the brain's prompt),
  and optionally the talker's instructions;
- **an operating mode** ([Operating modes](#operating-modes)): `session` or `journal`;
- **its records** (`records`, `journal` mode only): the file of its records configuration
  ([Journaled-Sessions.md → The records configuration](Journaled-Sessions.md#the-records-configuration));
- **language and voices:** the STT language, pinned and never auto-detected, and the TTS voice or
  the [characters](#characters);
- **the authority level it needs:** `ambient` or `explicit` ([Authority](#authority));
- **who may trigger it** (optional): a [speaker gate](#speaker-gating);
- **an audience** (optional): `child` imposes [Child audiences](#child-audiences);
- **which endpoints** may trigger it and where its output goes ([Voice Endpoints](#voice-endpoints)).

A voice app adds no new runtime. A session it starts is an ordinary Agent Harbor session launched
under the app's execution profile, narrowed by the voice inbound policy that matched the trigger.
It is recorded, listed and ended like any other session.

### Backends

A voice app names the provider of every leg of its session: the STT (with the language pinned), the
talker's LLM, the TTS, and, through its execution profile's `agent` and `model`, the brain. There is
no implicit default: an app that leaves a leg unnamed fails validation. A leg may name a provider
that runs on the user's own hosts (a local STT service, a local model server, a local TTS) or a
hosted one; [Child audiences](#child-audiences) forbid the hosted ones.

### Managers are voice apps

Each workspace's Manager name
([Voice Activation → Several Manager names](Voice-Activation.md#several-manager-names)) is that
workspace's **built-in Manager voice app**: its trigger is the name, of kind `leader`; its mode is
`dictation`; its profile, prompt and operating mode are the configured Manager's. Voice Activation's naming,
vetting, say-it check and wake stages stay authoritative for it.

There is no concept of several Managers. A voice app that should work the way the Manager works
declares the `journal` [operating mode](#operating-modes); it holds no Manager role and no Manager
claim.

No two voice apps reachable from one endpoint share a trigger. This generalises Voice Activation's
rule that two workspaces may not share a name (MN-Q8).

### Operating modes

Each voice app declares how its sessions are operated. The ways the Manager is operated are
reusable ways to operate any agent session, a context-management strategy and not a role (the
operator's ruling of 2026-11-27):

- **`session`:** each trigger starts an ordinary session, as
  [Voice Apps](#voice-apps) describes. Its context is its prompt and what happens in it.
- **`journal`:** the app is a [journaled session](Journaled-Sessions.md) (_Approved 2026-12-18 by ZK
  (journaled sessions)._): its persisted records seed a base context, and a short-lived fork of it
  answers each trigger. The app's `records` key names its records configuration, a file of its
  Extension ([Journaled-Sessions.md → The records configuration](Journaled-Sessions.md#the-records-configuration)),
  and the app's `id` is the journaled session's handle (_Approved 2026-12-18 by ZK (journaled sessions)._). The strategy is specified there and not
  restated here.

An app in `journal` mode is still not a Manager: it gets no Manager claim, its consent comes from
its own execution profile as any session's does, and its sandbox is its profile's. An app with a
[child audience](#child-audiences) uses `session`, because a journal is kept beyond the session,
which rule c forbids.

### Trigger kinds

| Kind     | Where in the utterance                                      | Stages used                                                                                                    | Example                              |
| -------- | ----------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------------ |
| `leader` | it opens the utterance                                      | [Voice Activation → Wake detection stages](Voice-Activation.md#wake-detection-stages) 1–4, with the onset rule | "Vega, run the tests"                |
| `phrase` | anywhere; the trigger word plus a phrase verified around it | stage 1 (the spotter), then the excerpt's transcript and the [verifier](#the-verifier); **no onset rule**      | "добре, започваме играта на пансион" |

A `phrase` trigger may be an ordinary word, because the verifier decides. Voice Activation's vetting
rules 2–6 still apply to its spotted word; rule 1 (rare in conversation) does not.

## The Trigger Pipeline

```text
endpoint (always-on, on the device)
  mic ─► VAD ─► rolling buffer (RAM only, last 30 s) ─► keyword spotter (every reachable trigger word)
                                                               │ hit (word, time, score)
                                                               ▼
  hub (the user's own server or inference host)
  arbitration: the same hit from several endpoints within 1.5 s → one candidate;
               different triggers in one utterance → the earliest verified onset, one session
        │
        ▼
  excerpt: from the trigger's segment start (at most context_before, default 10 s, max 30 s)
           to the end of the utterance (VAD end, at most 8 s after the hit)
        │
        ▼
  STT, language pinned
        │
        ▼
  verifier: agent | rules | rules-then-agent ──► verdict { real | not, confidence, reason, id }
        │ real                                              │ not
        ▼                                                   ▼
  speaker gate, if declared                       excerpt and transcript discarded;
        │ pass                                    a counter row without audio or text
        ▼
  voice inbound policy → session under the app's execution profile
        │
        ▼
  acknowledgement on the endpoint, then the dictation or the call
```

### The rolling buffer

While an endpoint's always-on listening is on, it keeps the most recent **30 s** of microphone
audio in a ring buffer **in memory only**:

- The buffer is never written to disk, swap included: it is locked memory where the platform allows
  it, and it is excluded from crash dumps.
- It is overwritten continuously and cleared when listening is switched off.
- Without a spotter hit, no audio leaves the endpoint (in
  [VAD-forward mode](#endpoints-too-slow-for-a-spotter), its speech segments do).

On a hit, only the **excerpt** leaves the endpoint, over its paired, encrypted link to the user's
own hub, for transcription and verification. The excerpt starts at the trigger's VAD segment start,
at most `context_before` before the hit (default 10 s; an app may raise it to 30 s when its verifier
needs the context), and ends at the utterance's VAD end, at most 8 s after the hit.

☐ _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._

- **The excerpt never reaches past the buffer:** it starts no earlier than the oldest audio the
  buffer still holds, so it is at most 30 s long. A `context_before` near 30 s and an utterance that
  runs on after the hit would otherwise ask for audio the buffer has already overwritten.
- **One excerpt per segment:** a VAD segment with hits gives one excerpt, carrying every hit inside
  it in the order of their times; the hub arbitrates them ([Arbitration](#arbitration)).
- **A long segment is cut:** a segment still open 8 s after its first hit ends its excerpt there,
  and the speech after the cut is a new segment, which a later hit can start an excerpt from.

- **The excerpt request.** The endpoint sends the excerpt as one signed request
  ([Pairing and signed requests](#pairing-and-signed-requests), step 6), once its segment has ended
  or been cut, to `POST /api/v1/voice/endpoints/{endpointId}/excerpts`. The query, which the
  signature covers, carries:
  - `segment`, the number of the segment since the endpoint started listening;
  - `start`, the RFC 3339 time (milliseconds) of the excerpt's first sample;
  - `level`, the segment's signal level in dBFS, the tie-break of [Arbitration](#arbitration);
  - `hit`, once for each hit in time order: `<offsetMs>:<score>:<trigger>`, where the trigger word
    begins in the excerpt, the spotter's score from 0 to 1, and the trigger's id, percent-encoded.

  The body is the audio: 16-bit little-endian PCM, 16 kHz, mono, at most 30 s.

- **The clocks need not agree.** The hub takes a hit's age from the endpoint's own clock, the
  request's signed timestamp less `start` and the hit's offset, and counts it back from when the
  request arrived.
- **What the hub does with it.** It holds the excerpt in memory only, until arbitration drops it or
  the verifier decides it, and answers before either. It holds at most 4 undecided excerpts of one
  endpoint. A hit whose trigger no enabled voice app or Manager has is ignored, and an excerpt left
  with none is dropped. Unpairing the endpoint drops what is held of it.
- **Only over an encrypted link.** The excerpt is room audio, and a signature proves who sent it
  without hiding it. An endpoint sends excerpts only to a hub it reaches over `https` (or on its own
  loopback address). Given a plain-`http` hub it sends none, and since its hits could then lead to
  nothing, it does not listen for triggers and its heartbeat says why (`cannotListen`).

- **A `not` verdict:** the hub discards the excerpt and its transcript at once. It keeps a counter
  row (app, endpoint, time, verdict, verifier id) with no audio and no text.
- **A `real` verdict:** the excerpt becomes the session's first input, under the voice artifact
  retention of [Voice Activation → Configuration](Voice-Activation.md#configuration), or under
  [Child audiences](#child-audiences) when the app declares one.
- **An unreachable hub:** the endpoint drops the hit and keeps no queue.

A capable endpoint may run the STT and the verifier itself; nothing then leaves it until a `real`
verdict.

### Endpoints too slow for a spotter

An endpoint that cannot run the keyword spotter in real time beside its other work may run only
the VAD, in **VAD-forward mode**. Each speech segment it detects goes over the same paired,
encrypted link to the hub. The hub runs the spotter on it, and on a hit cuts the excerpt from the
segments it holds, exactly as the endpoint would have, under the same three rules of
[the rolling buffer](#the-rolling-buffer) (_approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)_): no earlier than
the oldest audio its ring holds, one excerpt per segment, and a long segment cut 8 s after its first
hit.

- **The privacy cost:** speech in that room leaves the endpoint without any trigger. It stays in
  the home, on the user's own hub, but this is the baseline the on-device spotter exists to avoid.
- **The hub holds no more than the endpoint would:** the segments go into a per-endpoint ring of
  the same 30 s, under [the rolling buffer's](#the-rolling-buffer) rules (memory only, never on
  disk, overwritten continuously). A segment without a hit is never transcribed, stored or logged.
- **It is chosen per endpoint by the user** (`listening = "vad-forward"` in
  [Endpoint configuration](#endpoint-configuration)), and the endpoint's registry entry shows it.
  It is never the default: when pairing measures that a device cannot run the spotter in real
  time, the pairing flow offers this mode with its privacy cost and leaves the choice to the user.

_VAD-forward mode approved 2026-11-29 by ZK (voice-apps q8)._

_Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9):_

- **The segment request.** The endpoint sends each segment as signed requests
  ([Pairing and signed requests](#pairing-and-signed-requests), step 6) to
  `POST /api/v1/voice/endpoints/{endpointId}/segments?segment=<n>&chunk=<k>&start=<t>&final=<0|1>`.
  `segment` numbers the endpoint's segments since it started listening, `chunk` numbers the pieces
  of one segment from 0, `start` is the RFC 3339 time (milliseconds) of the chunk's first sample,
  and `final=1` marks the segment's last chunk. Because they sit in the query, the signature covers
  them. The body is the audio: 16-bit little-endian PCM, 16 kHz, mono. A long segment is sent in
  chunks of at most 5 s, as it is heard, so the hub's spotter never waits for a segment's end. The
  hub refuses a chunk that is not the next one of its segment, one over 5 s, and any chunk from an
  endpoint whose entry is not `listening = "vad-forward"`. It writes the chunks only into the
  endpoint's ring.
  _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9):_ the ring holds at most the samples of 30 s, whatever the
  `start` times say, and the hub drops audio 30 s after it received it, by its own clock, also from
  an endpoint that fell silent. _Proposed 2026-12-25, pending approval:_ starts move forward: a chunk that starts more than 10 ms before the
  end of the audio held is refused within its segment (`409`), and as the first chunk of a segment
  it means that the endpoint's clock went back, so the hub clears the ring and holds the new segment
  from there. An endpoint whose clock is corrected needs no reset: it loses at most the audio the
  hub held for it.
- **Only over an encrypted link.** An endpoint in this mode sends segments only to a hub it reaches
  over `https` (or on its own loopback address). Given a plain-`http` hub, it does not listen in this
  mode, and its heartbeat says so (`cannotListen`). Signed requests prove which endpoint sent the
  audio but do not hide it, and this mode sends speech that no trigger asked for.

### The verifier

A voice app's verifier is one of:

- **`agent`:** a short prompted model call, and the default for a `phrase` trigger. It receives the
  excerpt's transcript, the app's verifier prompt, the time of day and the endpoint's room label,
  and returns `{ "verdict": "real" | "not", "confidence": 0–1, "reason": "…" }`.
  - **The prompt** defines what counts as a real trigger for the app and gives labelled examples of
    real and not-real utterances. The definition covers how people actually start the app, requests
    to the device included ("put on …", "can we … now?"), not only announcements.
  - **The call** runs with the model's reasoning off unless the app sets `reasoning = true`,
    because a verdict is on the path to the acknowledgement.
  - **Its limits:** it runs under the app's execution profile with no tools, and its budget is
    capped per call and per day. A timeout or an error is `not`.
- **`rules`:** ordered patterns over the pinned-language transcript of the excerpt: `reject`
  patterns, checked first; `accept` patterns (regular expressions over normalised words, with the
  trigger word as a slot); a minimum STT confidence. It is deterministic and has no network access.
  An app chooses it where no model is reachable; hand-written patterns miss phrasings their author
  did not foresee.
- **`rules-then-agent`:** the rules decide when a pattern matches; otherwise the agent decides. An
  app chooses it explicitly.

The verdict, the verifier's id and version and, for an agent, the model are recorded with the
session the verdict starts, or in the counter row when the verdict is `not`. _Found by VA-P2b–P2d:
on a fresh set, the agent alone met the thresholds and the rules did not. Approved 2026-12-03 by ZK (via voice-mgr)._

### Arbitration

One utterance may be heard by several microphones, for example in rooms that share open air. The
hub treats hits of the same trigger from different endpoints within **1.5 s** of each other as one
candidate. It decides 1.5 s after the first of them reaches it, not 1.5 s after the hit: an endpoint
reports a hit only once its VAD has closed the segment, so the same utterance can reach the hub from
another room after the first endpoint's window would have ended. It verifies the excerpt with the
highest spotter score, with signal level as the tie-break, and tells the other endpoints to drop
theirs. _Found by VA-P3's arbitration test; approved 2026-11-30 by ZK (voice-apps q9)._

Hits of different triggers within one utterance (one VAD segment) are one arbitration, and one
utterance starts at most one session. The hub verifies the candidates in the order of their onsets;
the first the verifier passes wins, and the others are dropped, their excerpts with them. A trigger
word inside the winning excerpt is part of the request the winner receives. So "Vega, start the
classroom game" goes to the Manager (`Vega`), which may start the classroom app under its own
authority; the word `classroom` does not start that app directly. ☐ Not implemented: VA-I3 of
[the Voice Apps plan](../milestones/2026-11-27-Voice-Apps.milestones.org).

The output endpoint is chosen separately: the app's declared output endpoint if it is online,
otherwise the endpoint that heard the trigger best. Room labels are informational: no gate or
authority rule assumes that one room means one device or one person.

### Nested triggers and task switching

While a voice app's session runs on an endpoint, the endpoint keeps listening for the other
triggers that may run there. A second trigger heard during the session is a **nested trigger**:

1. **Only a whole, verified trigger interrupts.** Ordinary speech in the room never does. The
   session's own speech never fires a trigger: the endpoint runs acoustic echo cancellation on its
   own playback (on Android phones the platform's echo canceller), and a spotter hit during
   playback is dropped unless the cancelled signal shows a person spoke. An endpoint that carries a
   call session must have working echo cancellation, checked on that device before its first
   session; a board without one only plays short lines, half duplex
   ([Device classes](#device-classes)).
2. **The running session pauses at once.** Its speech stops at the end of the current word, its
   brain stops receiving audio, so it does not hear the aside, and a short sound marks the switch.
   Spoken output is paused, never ducked under the other voice.
3. **The other app answers under its own rules and authority.** The paused app lends it nothing and
   gives it nothing: no transcript and no context. While a child-audience session is paused, the
   [child-safety output gate](#child-audiences) also applies to the other app's speech on that
   endpoint.
4. **A short aside returns by itself.** After the other app's last reply and 8 s without a
   follow-up, the paused session resumes at a turn boundary, with a one-line recap in its own
   voice.
5. **A long aside backgrounds the session.** If the other app opened a call or asked the user
   something, the session stays paused with its state kept by its brain. It resumes on its trigger
   or its resume phrase, and ends normally after 10 minutes without either.
6. **A stop phrase from an allowed speaker stops whatever is speaking,** the session or the other
   app.
7. **Explicit modes are separate.** A mode started on a trusted device runs on that device as its
   own endpoint; the session pauses while it runs there.

**During a child-audience session, only listed apps.** A parent's verified voice (the
[speaker gate](#speaker-gating) matching an allowed parent) may invoke the apps a parent lists
for use during child sessions; the list is empty by default. A listed app runs under its own ambient
authority, as in rule 3, with the [child-safety output gate](#child-audiences) on its speech on that
endpoint. Every other trigger stays paused, as [Child audiences → g](#child-audiences) says.

_Approved 2026-11-27 by ZK (voice-apps q5); the 8 s auto-resume, echo cancellation on call
endpoints and the child-session exception (D19 (a)) approved 2026-11-29 by ZK (voice-apps q3)._

## Authority

### Ambient and explicit input

Every voice input has an **input mode**, recorded with everything it causes:

- **`explicit`:** the user started the mode on a **trusted device**, a device signed in to the
  user's Agent Harbor account and enrolled to it
  ([Executor Enrollment → Device identity](Executor-Enrollment.md#243-device-identity)), by a
  deliberate act: a press of the microphone control, hold-to-talk, answering a call, or switching on
  a dictation mode in the app. The mode shows its recording indicator for as long as it lasts, and
  it ends by an explicit end
  ([Voice Activation → Activation Modes](Voice-Activation.md#activation-modes)).
- **`ambient`:** heard by an always-on microphone, through a wake or a trigger and not through a
  deliberate act on a trusted device. This covers the desktop's always-on listener and every voice
  endpoint. Anyone in the room, a recording or a television can produce ambient input, so ambient
  input never carries the user's full authority, whatever the speaker gate says.

### Authority levels and escalation

| Level  | Input                                                               | What it may do                                                                                                                       |
| ------ | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| **V0** | `ambient`, any voice                                                | start a voice app declared safe for anyone, under that app's own execution profile; nothing in the user's fleet                      |
| **V1** | `ambient`, and the [speaker gate](#speaker-gating) matches the user | V0, plus apps restricted to that user's voice; it may **propose** fleet work, which does nothing until the user taps it              |
| **V2** | `explicit`                                                          | what the user could do by typing, after the read-back of [Voice Activation → Activation Modes](Voice-Activation.md#activation-modes) |

**Escalation is by a tap only.** A V1 proposal is a card on a trusted device showing exactly what
would run, where it was heard and whose voice it sounded like, with **Do it** and **Ignore**. Only
what the card shows runs, as the user's own request. No spoken word raises a level: not "yes", and
not a spoken PIN, because whoever can speak the trigger in the room can speak those too, and everyone
in the room hears them. A card goes to **one trusted device at a time**, the one Notification
Routing's [presence-aware resolution](Notification-Routing.md#presence-aware-resolution) picks, never
to several at once. A card that nobody answers **expires** after `proposal_expiry` (default 10
minutes) and runs nothing; the expiry is recorded in the [audit](#audit).
_Approved 2026-12-07 by ZK (voice-apps design to spec)._

A child-audience app never goes above V0 and makes no proposals
([Child audiences → a](#child-audiences)). _Approved 2026-11-27 by ZK (voice-apps q5)._

### The desktop's always-on Manager wake

The desktop's always-on listener is an ambient source like any endpoint, with one allowance for
the person at the device whose microphone heard the wake:

- **The operator is present at that device:** the request goes ahead after the read-back of
  [Voice Activation → Always-On Listening](Voice-Activation.md#always-on-listening), as written
  there: to the session waiting for input on screen, or to the Manager. Presence is Notification
  Routing's: its presence tracker counts the user **at the screen** on that device (Notification
  Routing → Whereabouts), and for this decision the input window is **60 s**, not the routing
  default of 10 minutes. Any other presence signal the tracker gains counts the same way.
- **Otherwise it becomes a card:** when the device is not "at the screen" (no input within 60 s,
  or the OS session locked), or the tracker shows the user at the screen on another device, the
  request becomes a V1 proposal ([Authority levels and escalation](#authority-levels-and-escalation)).
  The spoken "OK" of the read-back never stands in for presence.
- **A presence signal never identifies who is speaking:** it allows only the desk's own read-back
  path. The speaker gate and the authority levels apply as everywhere else.

_D4 approved 2026-11-29 by ZK (voice-apps q3; the text as written)._

### Audit

Every trigger decision is recorded with the endpoint, the app, the time and the input mode; the
verifier's verdict and id; the speaker gate's result and score; the inbound policy's id and
version; and the resulting session, or the counter row. A rejected decision carries no audio and no
text. The user reads the trail with `ah voice log` and on each endpoint's page in the WebUI.
_Approved 2026-12-07 by ZK (voice-apps design to spec)._

## Speaker Gating

A voice app may restrict its triggers to **enrolled speakers**: an allowlist (only these people,
`speakers.allow`, or only these people may start it, `speakers.start_allow`), or a denylist (anyone
except these people).

- A gate check compares the excerpt's speaker embedding with each enrolled profile in the household
  and passes when the best match is an allowed speaker above that speaker's calibrated threshold,
  with the second-best match at least a **margin** lower (proposed 0.10, measured in the plan's
  VA-P6). "Not sure who" fails the gate.
- **A gate is a signal, not authentication.** It prevents accidental input and enforces household
  rules. It does not stop a recording, a close imitation, or someone who sounds like the enrolled
  speaker.

**Enrollment** is [Voice Activation → Voice enrollment](Voice-Activation.md#voice-enrollment) for
each member of the household the user enrolls: the same passages, model, per-speaker calibration
(MN-Q6) and sealed storage (MN-Q7). A child is enrolled by a parent, in an explicit session the
parent starts; the child's profile is owned by the parent's account, kept only on the user's own
devices and vault, and deleted when the parent removes it. Re-enrollment is offered when a
speaker's scores drift.

| Failure                                                       | Result                                      | Cue                                                         |
| ------------------------------------------------------------- | ------------------------------------------- | ----------------------------------------------------------- |
| a false reject (distance, background sound, a changing voice) | the trigger does nothing                    | "heard, not acting" (MN-Q6), on a screen or as an earcon    |
| a false accept, a replay or an imitation                      | the app runs for someone not allowed        | bounded by the app's authority; the audit row has the score |
| the same utterance heard by two endpoints                     | the gate scores the arbitrated excerpt      | one decision                                                |
| no enrolled profiles                                          | gated apps never trigger; ungated apps work | the app shows "needs enrolled speakers"                     |

## Voice Endpoints

A **voice endpoint** is a device paired with the user's hub that has a microphone and sound output,
and optionally a screen. It runs the endpoint agent: the VAD, the rolling buffer and the spotter,
audio playback, and its screen when it has one. It has:

- an identity: a device key created at pairing and pinned by the hub, a device name and a room
  label;
- capabilities: the **surface** it declares at pairing, the same object every call surface
  declares ([Voice Channel → Surface capabilities](Voice-Channel.md#surface-capabilities)), with
  `kind = "endpoint"`: `mic`, `speaker`, its `screen` class, its `inputs`, and `shared` (an
  output-only endpoint has no `mic`; an endpoint in a shared room is `shared`). This spec does not
  redefine the object (call-surfaces Q2-D4; approved 2026-11-30 by ZK);
- an always-on switch with a visible indicator;
- an authority: **ambient**, and only ambient for a shared device (`shared = true`).

**Pairing** uses the second-device pattern of
[Sensitive Store Key Custody → A second device](Sensitive-Store-Key-Custody.md#a-second-device-old-phone-old-laptop-as-key-holder):
a short code shown on both screens (a screenless device reads it out through its speaker),
confirmed on a trusted device. The hub then accepts only that key's signed connections. Unpairing
from the trusted device revokes the key.

**The indicator** follows Voice Activation's goal that no audio is captured without a visible
recording indicator: a device with a screen shows a persistent listening mark; a screenless device
uses an LED where it has one; otherwise it plays a periodic soft tone. An always-on endpoint with
none of these is not allowed.

A phone's endpoint mode is a separate endpoint app: the Android terminal app
([Phone PWA → The Terminal App](Phone-PWA.md#the-terminal-app-android)), not the phone app or its
shell. A phone placed in a shared room holds no account, only its paired device key. How the
terminal app meets this contract on a phone (the microphone foreground service, kiosk, starting at
boot, charging) is Phone PWA's; this section holds what every endpoint must do, whatever the device.
_D9 decided 2026-11-27 by ZK (mobile-pwa q2, Decision 1)._

### Pairing and signed requests

The steps of pairing, and how an endpoint's requests are signed afterwards:

1. **The endpoint makes its key.** On first start, the endpoint creates an Ed25519 device key,
   in the platform's key store where that store holds Ed25519 keys (Android Keystore, a TPM).
   Otherwise the key is kept in a file only the endpoint's user can read, encrypted with a key that
   the platform's key store holds where the device has one, and it is decrypted only in the
   endpoint's memory to sign. _Approved 2026-12-27 by the principles council (key storage on
   phones)._ The key never leaves the device.
2. **It asks the hub.** It sends its device name, its public key, its [surface](#voice-endpoints)
   and a random 32-byte nonce. The hub answers with a pairing id, a nonce of its own and an expiry
   5 minutes later. At most 5 pairings from one source address wait on a hub at once; a sixth is
   refused. _Approved 2026-12-27 by ZK (tui answer):_ the endpoint reaches the hub only as "The hub's
   certificate" below says, and it signs this request too, with the key it sends. A key that is
   already paired is answered with its endpoint id, so an endpoint that missed its confirmation
   goes on as paired. A signature that does not verify is refused in the same way for a paired key
   and an unknown one, so nobody learns from a public key whether it is paired.
3. **Both show the code.** The endpoint and the hub derive the same 6-digit code: an HMAC-SHA256
   keyed with the label `AH/voice-endpoint/pairing/code/v1` over the device key, both nonces and
   the pairing id, reduced to 6 decimal digits. The endpoint shows it, or reads it out through its speaker.
4. **The user confirms on a trusted device.** The pending pairing is listed there, to every user
   allowed to pair endpoints on that hub, with the device name and surface; the typed code is what
   binds it to the device the user can see. The user **types the code** the endpoint shows and picks its room; a matching
   code pairs it. Three wrong codes cancel the pairing. The hub pins the key and writes the
   endpoint's entry in [`voice-endpoints.toml`](#endpoint-configuration).
5. **The endpoint learns the outcome** by asking about its pairing, signed with its key (step 6);
   it is told `pending`, `paired` with its endpoint id, or `cancelled`.
6. **Every later request is signed.** An endpoint request carries its endpoint id, a timestamp and
   a nonce, and an Ed25519 signature over the label `AH/voice-endpoint/request/v1`, the method,
   the path and query, the timestamp, the nonce and the SHA-256 of the body. The hub refuses a
   request from an unknown key or one that was unpaired, with a timestamp more than 60 s from its
   clock, or with a nonce it has seen in that window. A WebSocket is signed at its upgrade.

**The id that signs is the id in the path.** _Approved 2026-12-27 by ZK (tui answer)._ The request
of step 2, which has no id yet, signs as the key it sends: its `X-AH-Endpoint` carries that public
key in base64url, the same value as the `publicKey` in its body, and any other value is
`bad_signature`. A start is never `not_paired`: the hub holds nothing under a new key, and a new
device must still be able to start. An endpoint asks about its pairing
(step 5) as the pairing id, before and after it is confirmed. Every other request it signs as its
endpoint id, which it learns from that answer.

**The hub's certificate.** _Approved 2026-12-27 by ZK (tui answer)._ Every endpoint knows how to
recognise its hub before its first request, so no other server can answer in the hub's place. The
code of step 3 proves the endpoint to the hub, never the hub to the endpoint, so the code a person
types is only as safe as this check: an endpoint that accepted another server would pair through it.

- **The hub link.** An endpoint is given its hub as one string: the hub's `https` address and a
  mark that says how to verify it. "Add a device" on a trusted device shows the link as text to
  copy. The mark is one of two:
  - `https://<host>[:<port>]#fp=<sha256>` for a hub with a CA of its own. The fingerprint is that
    CA's SHA-256 SPKI fingerprint, as in the `ah login` token
    ([One-Click Cloud Launchers → Mode 2](One-Click-Cloud-Launchers.md#mode-2-raw-ip-or-tailnet-hostname-with-internal-ca-tls_mode--internal-ca)),
    written as exactly 64 lower-case hex digits. The endpoint verifies every connection as
    `ah login` verifies a pinned token: against that CA alone, for the address it was given,
    whatever its system trusts. The CA is trusted by its key, so its own dates are not checked. The
    certificate the hub serves is checked for its address and its dates, also when it is itself the
    pinned one. A hub never replaces its own CA while the CA's files exist.
  - `https://<host>[:<port>]#public` for a hub with a publicly trusted certificate. `<host>` is a
    DNS name, and the certificate must be valid for exactly that name. The endpoint verifies it
    against a list of public roots built into the endpoint itself, never against the device's own
    store, so a root installed on the device does not count. An endpoint without such a list
    accepts only `#fp=` links, and says so when it is given a `#public` one.
- **Anything else is refused** before the first request: no mark, both marks, a fingerprint in any
  other form, `#public` with an IP address, or any other text after `#`. The endpoint says what is
  missing. There is no trust on first use.
- An endpoint reaches no hub over plain `http`, except one on its own loopback address. Only that
  link has no mark: `http://<loopback address>[:<port>]`.

**Why a signed request was refused.** _Approved 2026-12-27 by ZK (tui answer)._ The `401` names one
of five reasons, as a `code` the endpoint can read. The hub checks in this order and answers the
first that fails:

| `code`          | When                                                                                                                                                                                                                                            | What the endpoint does                                 |
| --------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| `malformed`     | a signature header is missing or cannot be read                                                                                                                                                                                                 | keeps its endpoint id, shows the refusal, tries again  |
| `stale`         | the timestamp is more than 60 s from the hub's clock                                                                                                                                                                                            | the same                                               |
| `not_paired`    | the hub holds no pairing or endpoint with the id that signed: it was never paired, it was unpaired, or the hub forgot a waiting one; never for the start of step 2                                                                              | pairs again, with the same key; the only code for this |
| `bad_signature` | the signature does not verify with the pinned key, or the id that signed is not the one in the path (checked before `not_paired`); for the start of step 2, the id is not the `publicKey` in its body, or the signature does not verify with it | keeps its endpoint id, shows the refusal, tries again  |
| `replayed`      | the nonce was seen in the window                                                                                                                                                                                                                | the same                                               |

- **What a stranger learns.** `malformed`, `stale` and an id that is not the path's are answered
  before the hub looks anything up. `not_paired` is the same answer for every id the hub does not
  hold, and never says whether it once did. So a caller without the key learns only whether an id it
  already has is paired now. It cannot search for one: the hub draws each id at random (122 bits)
  and gives it only to the endpoint and to signed-in users. Only the request of step 2 names a key,
  and it is refused the same way for a paired key and an unknown one, so a device's public key
  finds nothing here either.
- **Not a refusal.** A hub that cannot read its registry, or the key pinned in it, answers `500`,
  never `not_paired`, so a fault on the hub does not make its endpoints pair again.

**Unpairing** from a trusted device deletes the pinned key at once: the hub closes the endpoint's
open connections and refuses its next request. The entry in `voice-endpoints.toml` stays, so a
device paired again keeps its settings. The registry lists every endpoint with its device name,
room, surface, when it was paired and when it was last seen; the room can be changed there.
_Approved 2026-12-12 by ZK (VA-I1 pairing and signed requests)._

**Which hubs.** _Proposed 2026-12-25, pending approval._ Only a hub configured for a single user
serves the voice endpoint routes. Any other server answers `404` on every one of them, and so does a
server whose configuration does not settle which of the two it is: one with no `deployment_mode`
beside a database other than SQLite.

### Health

_Approved 2026-11-27 by ZK, with the outage grouping and the deaf window (voice-apps q5)._ An
always-on endpoint that stops listening fails silently: nobody in the room can tell a deaf phone
from a quiet one. The hub therefore watches every paired endpoint and says when one stops working.

**The heartbeat.** Every endpoint sends a signed heartbeat every 30 s carrying: its uptime; the
audio frames processed since the last beat and a percentile of their level; the time of the
spotter's last hit; and, where the device has them, the Wi-Fi signal strength (RSSI), battery %,
temperature, charging state and charge-cap state. It carries no audio and no transcript. The
endpoint registry keeps each endpoint's last heartbeat and derives its state from them:

| State            | When                                                                                                                   | Raised to the operator                      |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- |
| **dead**         | 3 heartbeats missed in a row                                                                                           | yes                                         |
| **deaf**         | frames arrive, but their level stays flat for 5 minutes while the endpoint is listening (a muted or failed microphone) | yes                                         |
| **not charging** | a device meant to be on its charger reports it is not charging: usually a power cut or an unplugged charger            | yes, with the battery's estimated time left |
| **hot**          | temperature above about 45 °C                                                                                          | yes                                         |
| **listening**    | none of the above                                                                                                      | no                                          |

**The battery's time left.** ☐ _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._ The **not charging** item
estimates it from the endpoint's own beats on battery (its `powerLog` included). It takes the
linear drain rate, the fall in battery % per hour, over the samples of the last 30 minutes on
battery. With fewer than two such samples at least 5 minutes apart, or a level that has not
fallen, it shows no estimate yet. It shows the estimate rounded to whole hours, as "about N h"
("under 1 h" below one hour). Each beat updates it while the condition holds.

**How the hub measures the states.** ☐ _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._

- **dead:** no beat has arrived for more than three beat intervals (90 s).
- **deaf:** every beat of the last 5 minutes says `listening` is `on` and carries frames, and in
  each the level is flat. Flat means the 95th percentile is under the silence floor (-66 dBFS, the
  terminal's own self-test floor), or it is within 0.5 dB of the median (a stuck input). A beat
  that is not `on` starts the 5 minutes again, so a session or the endpoint's own playback never
  makes it deaf.
- **not charging:** an endpoint that reports a charging state is meant to be on its charger, and it
  is not charging when that state is `on_battery`. A charge cap that holds the battery
  (`held_by_cap`) is not an alert.
- **hot:** the reported temperature is above `[voice.terminals] max_battery_temp_c` (default 45).
- **One home** is the endpoints of one hub's [`voice-endpoints.toml`](#endpoint-configuration),
  which describes a home. Its outage item groups them.

Each raised state is a level-triggered notification in
[Notification Routing](Notification-Routing.md#level-triggered-condition-mirrored-notifications):
one item per endpoint and condition (`correlation_id` `endpoint:<device>:<state>`), kept current
while the condition holds and retracted when it clears. When two or more endpoints of one home
become dead within the same 90 s, they are raised as **one** item, "likely a power or network
outage", listing them (`correlation_id` `endpoint-outage:<home>`), in place of one item each. The
registry and the states are this spec's; the route to the operator is Notification Routing's.

**The heartbeat request.** _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._ Every endpoint, a phone's
terminal app and a small board alike, sends its beat as one signed request
([Pairing and signed requests](#pairing-and-signed-requests), step 6) to
`POST /api/v1/voice/endpoints/{endpointId}/heartbeat`, signed as that endpoint id. The body names
what the beat carries:

- `uptimeSecs`;
- `listening`: `on`; `off`; `playing` while a half-duplex endpoint plays sound of its own and does
  not listen; or `session` while a voice session (a dictation, a call) holds the microphone, after
  which the endpoint listens again. A `playing` or `session` beat never counts towards **deaf**;
- `cannotListen`: why the endpoint is not listening although it should be (a capture device that
  failed or is missing, a mode it cannot run), or absent;
- `frames`, the audio frames processed since the last beat, and `levelP50Dbfs` and `levelP95Dbfs`,
  the median and 95th percentile of their levels (absent when `frames` is 0);
- `lastSpotterHit`, RFC 3339, or absent. An endpoint in
  [VAD-forward mode](#endpoints-too-slow-for-a-spotter) leaves it out; the hub records its own
  spotter's hits for that endpoint instead;
- where the device has them: `rssiDbm`, `batteryPct`, `temperatureC`, `chargeCapped`, and
  `charging`, one of `charging`, `held_by_cap` (on its charger, with the charge cap holding the
  battery: no **not charging**), `full` and `on_battery`;
- `restarts`, where the endpoint restarts its own audio pipeline (a phone's self-test): how many
  times it did since the last beat;
- `powerLog`: the charging states and battery levels recorded while the endpoint could not reach
  the hub, each `{ "at", "batteryPct", "charging" }` with the same `charging` values, sent once
  with the first beat after it reconnects (_On reconnecting_ below). It holds at most the last
  24 h, oldest first, and at most one sample a minute (1440). A longer backlog drops its oldest
  samples, and the hub refuses a longer list;
- `notes`: the configuration keys the endpoint cannot honour, each `{ "key", "reason" }`
  ([Endpoint configuration](#endpoint-configuration)).

_Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9):_ a beat holds at most 32 notes; a note's `key` is at most 64
bytes of UTF-8, and its `reason`, `cannotListen` and `lastSpotterHit` at most 512. The hub refuses a
beat beyond these, and an endpoint shortens its own texts to fit, at a character boundary.

The hub keeps the latest beat per endpoint, and the registry shows it, with the notes. The answer
carries `configVersion`, which changes whenever the endpoint's entry in `voice-endpoints.toml`
changes, so an endpoint learns within one beat that it should read its entry again. Unknown fields
are refused, so a beat can never carry audio or a transcript by mistake.

**On reconnecting,** an endpoint sends the charging states and battery levels it recorded while it
could not reach the hub, so the registry shows how long it ran on battery and whether it drained.

**Recovery.** An endpoint resumes listening after a reboot or a power loss with nobody touching it,
and never resumes without its [indicator](#voice-endpoints). An endpoint that cannot listen says so
in its heartbeat rather than going quiet. From a trusted device the operator can restart an
endpoint's listener or reboot the endpoint. Phones stay on their chargers; when power returns
before the battery drains nothing is needed, and after a full drain the operator switches the phone
on by hand (mobile-pwa q2, decisions 4 and 5, approved 2026-11-27 by ZK).

### Rooms

A home is described as **rooms**, and every endpoint is placed in one room (its room label). A room
may hold several endpoints, and a home typically has several rooms with an endpoint each, for
example the room where a game is played, the kitchen and the bedrooms. Rooms are used to:

- **bind a voice app to places:** an app's triggers may be limited to the endpoints of named rooms,
  and its output endpoint chosen per room, so that a game started in one room answers there and is
  not started by the same words heard in another;
- **say where something was heard** in proposals, cues and the audit, in words the user knows
  ("heard in the kitchen").

Rooms never decide authority or identity: rooms that share open air hear each other, so the
[arbitration](#arbitration) rules and the speaker gate apply across rooms, and "the home" in
[Child audiences → g](#child-audiences) is every endpoint of every room. _Room placement approved
2026-11-27 by ZK (voice-apps q4)._

### Device classes

- **Android phones.** Always-on capture needs a native app with a microphone foreground service
  (`foregroundServiceType="microphone"` from Android 11; `FOREGROUND_SERVICE_MICROPHONE` and
  `RECORD_AUDIO` from Android 14), started while the app is in the foreground
  ([Android foreground service types](https://developer.android.com/develop/background-work/services/fgs/service-types)).
  A web page is not an always-on endpoint: browsers stop capture when the screen turns off.
  The endpoint app is a separate app
  ([Phone PWA → The Terminal App](Phone-PWA.md#the-terminal-app-android)), not the phone app or its
  shell.
- **Small boards** (Raspberry Pi class) need a USB microphone; whether a spotter fits beside other
  workloads is measured per device. **Without an echo canceller** such an endpoint is half duplex:
  it does not listen while it plays sound of its own, and the room's other sources (a TV, a
  receiver) reach its microphone unfiltered, so only the trigger and the speaker gate keep that
  sound from acting. Echo cancellation is a per-endpoint setting (`echo_cancel`,
  [Endpoint configuration](#endpoint-configuration)). _Half duplex without echo cancellation on a
  small board: accepted 2026-11-29 by ZK (voice-apps q7)._
  - **Open alternative: software echo cancellation on the board** (WebRTC AEC in PipeWire's
    echo-cancel module). Its limits: it cancels only what the board itself plays, never a cable box
    or a TV app, whose sound the board never receives as a reference; it needs PipeWire on the board
    and the media centre's sound routed through it; and it adds steady CPU load on a slow board.
    Revisit it when the board plays replies through the room's speakers, when the board's own
    playback causes missed or false triggers in use, or when the board is replaced by a faster
    one.
  - **What the endpoint service installs on a board:** one folder under the board user's home and
    one service unit that runs as that user, with CPU and memory limits. Nothing else is installed
    system-wide. Uninstalling disables the unit and removes the unit and the folder, which leaves
    the board as it was. _Approved 2026-12-07 by ZK (voice-apps design to spec)._
- <a id="webos-tvs"></a>**webOS TVs** are **output-only** endpoints (`screen`, `speaker`). LG
  states that webOS TV apps cannot capture audio from the built-in microphone, the Magic Remote or a
  connected microphone, and that WebRTC capture is limited to contracted partner apps
  ([LG developer forum, 2024](https://forum.webostv.developer.lge.com/t/audio-user-input/6711);
  [2025](https://forum.webostv.developer.lge.com/t/webrtc-getusermedia-webos-24/27587)). A
  Developer-Mode web app can show a session and play the hub's audio. Without any app on the TV, a
  paired controller can show a short **toast** over whatever is on screen, including over an HDMI
  input and over streaming apps (observed on a 2022 webOS TV, 2026-11-28).
- **Displays reached through other devices** (for example a media centre, an AV receiver and a TV
  in one HDMI chain). The endpoint brings itself on screen with the takeover methods its
  configuration lists, tried in order (`takeover`, [Endpoint configuration](#endpoint-configuration)):
  - `cec`: the endpoint's own HDMI-CEC Active Source, which the devices downstream follow, even out
    of a TV app. It is the default wherever the endpoint has a CEC adapter.
  - `receiver`: the AV receiver's network control selects the endpoint's input (for example Onkyo's
    eISCP).
  - `tv`: the TV's network control selects its input (for example LG webOS's SSAP).

  Returning to the previous source sets that input explicitly on each device the takeover changed,
  because a device that follows CEC may otherwise pick the endpoint again. A takeover only selects
  inputs; it never changes a device's settings. _D21 (a) approved 2026-11-27 by ZK (voice-apps q4);
  made general 2026-11-30 by ZK._

- **Spoken lines on an output that cannot mix.** A device that plays one source at a time (an AV
  receiver, a TV's speakers while an HDMI input plays) cannot put a short line over what is
  playing, and switching its input to say one line would interrupt the room. The endpoint
  therefore uses one of these strategies (`spoken_line`, [Endpoint configuration](#endpoint-configuration)):
  - `pause`: when the source playing is the endpoint's own media player, the endpoint pauses it,
    plays the line through the same output and resumes. It is always tried first.
  - `duck`: otherwise the endpoint lowers the external output over its network control and plays
    the line on a **local speaker** of its own (for example a small powered speaker on the USB
    microphone's headphone output). The duck is a volume ramp (`duck.ramp_db`, `duck.ramp_secs`)
    or the device's own mute, if the device lets its mute level be set (`duck.method = "mute"`,
    `duck.mute_level_db`). The volume then returns to exactly where it was.
  - `local`: the line plays on the local speaker with no duck, for an output with no network
    control.
  - `screen`: no sound; the line is shown on the endpoint's screen or as a toast.

  **Limits every strategy keeps:** the volume is never raised above where the duck found it; no
  input is switched for a line; other zones and every setting are left as they are; a line lasts at
  most 10 s. Without an echo canceller the endpoint does not listen while its local speaker plays.
  When its local speaker is on the microphone's headphone output, the microphone's own monitoring
  (its mix of the microphone into that output) must be off, or the speaker replays the room; the
  endpoint checks this where the microphone reports it. _Approved 2026-11-30 by ZK (voice-apps
  "duck" answers, made general)._

### Endpoint configuration

Each endpoint is declared under its device name in the hub's `voice-endpoints.toml`, in the user's
configuration directory (`~/.config/agent-harbor/` on Linux and macOS). It is its own file, because
it describes a home rather than one machine, and unknown keys in it are refused. Pairing writes an
entry with the measured defaults; the user edits it, or uses the endpoint's settings on a trusted
device, which writes the same keys. Every key may be left out:

```toml
# voice-endpoints.toml: an example home
[rooms]
names = ["living room", "office", "kitchen"]

[endpoints."living-room-board"]
room        = "living room"
listening   = "vad-forward"            # "spotter" (default) | "vad-forward"
echo_cancel = "none"                   # "platform" | "software" | "none"
takeover    = ["cec", "receiver"]      # tried in order; [] means never take over the display
spoken_line = ["pause", "duck"]        # tried in order

[endpoints."living-room-board".receiver]
control = "eiscp"                      # an example: Onkyo/Integra network control
host    = "receiver.home.arpa"

[endpoints."living-room-board".local_speaker]
device = "usb-mic-headphone-out"       # an output of the endpoint itself

[endpoints."living-room-board".duck]
method      = "ramp"                   # "ramp" | "mute"
ramp_db     = 15
ramp_secs   = 1.5
mute_level_db = -20
```

| Key                              | Default                                                           | How the default is found                                                                                                                                                                             |
| -------------------------------- | ----------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `room`                           | none; pairing asks                                                | the user names it at pairing ([Rooms](#rooms))                                                                                                                                                       |
| `listening`                      | `spotter`                                                         | pairing measures the spotter's cost; if it cannot run in real time, pairing offers `vad-forward` with its privacy cost, and never picks it alone                                                     |
| `echo_cancel`                    | `platform` where the platform has one (Android), otherwise `none` | the device class                                                                                                                                                                                     |
| `takeover`                       | `["cec"]` where the endpoint has a CEC adapter, otherwise `[]`    | the endpoint's HDMI-CEC scan at pairing                                                                                                                                                              |
| `spoken_line`                    | `["pause", "local", "screen"]`, filtered to what the endpoint has | the endpoint's own player, its outputs and its screen                                                                                                                                                |
| `receiver`, `tv`                 | none                                                              | devices found on the local network by their discovery protocols (for example SSDP, mDNS, a receiver's own discovery broadcast) are offered at pairing, and are used only once the user confirms them |
| `local_speaker.device`           | none; `duck` and `local` need it                                  | the endpoint's own audio outputs, offered at pairing                                                                                                                                                 |
| `duck.ramp_db`, `duck.ramp_secs` | 15 dB over 1.5 s                                                  | fixed                                                                                                                                                                                                |
| `duck.mute_level_db`             | −20 dB                                                            | fixed; used only with `method = "mute"`                                                                                                                                                              |

**A phone terminal's screen settings** are the hub's own, the same for all its terminals, and are not
in this file: `screen_off_secs` (default 15) and `stay_on` (default `false`: a phone on its charger
does not stay lit) under `[voice.terminals]` in the hub's configuration
([Phone PWA → The Terminal App](Phone-PWA.md#the-terminal-app-android)). The hub sends both in the
answer to the endpoint's signed `GET /api/v1/voice/endpoints/{endpointId}/config`, as
`"terminals": { "screen_off_secs", "stay_on" }`, beside the endpoint's entry. `configVersion` covers
them too. So a terminal reads them at start and whenever a heartbeat's `configVersion` differs from
the one it holds, and applies them at once. Until it has read them it uses the defaults. An endpoint
that is not a phone ignores them. Any endpoint ignores a field of this answer that it does not know,
outside the entry, so a hub and its endpoints need not be updated together.
_Approved 2026-12-27 by ZK (tui answer)._

`receiver` and `tv` each hold `control`, the device's network-control protocol, and `host`. A key
the endpoint cannot honour (`takeover = ["cec"]` with no CEC adapter, `duck` with no
`receiver`) is reported on the endpoint's registry entry and skipped, so the next strategy in
the list is used. _Approved 2026-11-30 by ZK._

**How an endpoint reads its entry.** _Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)._ The file lives on
the hub, so an endpoint asks for its own entry with a signed
`GET /api/v1/voice/endpoints/{endpointId}/config`, at start and whenever a heartbeat's
`configVersion` differs from the one it holds. The answer is `{ "configVersion", "entry" }`, the
entry under the endpoint's device name with the file's own key names (`{}` when the file has none),
and never another endpoint's. A file the hub cannot parse, or one with unknown keys, is answered
with `422` and the code `config_unreadable` (_Approved 2026-12-27 by the principles council (q-20261224T134833-f7c9d9)_: the reason, which quotes the
file, goes to the hub's log only, never to the endpoint). The endpoint then keeps the entry it last
read, and the registry shows the error. The endpoint parses the entry with the same strict rules,
keeps it in memory only, and reports the keys it cannot honour in its heartbeat's `notes`.

## Characters

A voice app in `call` mode may declare **characters**. Each has a name, a personality card and a
TTS voice. Every talker reply is one or more segments, each tagged with exactly one character, and
each segment is spoken in that character's voice. The characters are voices of the call's one mind
([Voice Channel → Manager Thinking Assistant Contract](Voice-Channel.md#manager-thinking-assistant-contract)):
none of them refers to a thinking assistant or any agent.

- **Addressed by name:** only that character answers.
- **Addressed to the group:** one or two characters answer, chosen by the brain. A character with a
  mischief budget may answer out of turn within it.
- **Not addressed:** no character speaks. Silence is a correct reply.
- **Barge-in:** the user's speech stops the current segment (the call's VAD policy), and the
  reply's later segments are not spoken: the next reply answers what the user said.
- **Who is speaking:** the call's panel on a screen shows the character whose segment is playing.
  _Approved 2026-12-07 by ZK (voice-apps design to spec)._
- **Actions:** a character asked to do something says in words what it does. A character never asks
  for a physical action of its own accord.

**How a segment is tagged.** The talker writes each segment on its own line, opening with the
character's name in square brackets: `[Miss Sophie] Well done, that's right!`. The call engine splits
the reply at those lines and never speaks the brackets or the name. A line with no tag continues
the segment before it; a reply whose first line has no tag, or a tag naming no declared character,
is spoken by the app's first character, and the engine counts it in the call's timings, so a
talker that drifts from the format can be seen. The talker learns the names and the format from
the app's prompt, which the product opens with the declared characters. A call with no characters
has no tags. The call's `transcript` event carries the segment's `character`, and the panel shows
it while the segment plays.
_Approved 2026-12-12 by ZK (VA-I8 segment tags)._

The brain keeps each character's state (its card, what it has said, and any per-character counters
the app's prompt defines) and refreshes the talker's brief with it between turns.

A voice for a character is either a stock voice or a voice cloned from a reference. A reference must
be the recorded voice of a person who consented to that use, or a synthetic voice. It is never a
child's voice, and never a voice taken from a film, a recording or any person who did not consent.
A cloned voice is that person's biometric data: it is sealed in their vault and used only by the
backends the app names.

## Child Audiences

A voice app that declares `audience.kind = "child"` (with `audience.age`) is held to the rules below
**by the product, not by its prompt**. An app that declares a child audience and asks for anything
they forbid fails validation when it is installed.

a. **No fleet authority at all.** The session's profile is forced to `workspace = none`; no
capabilities, credential references, MCP servers or tools; no sub-sessions;
`delivery_rights = reply_only`. The app has no proposal or escalation path: a request to do
anything outside the game is answered in the app's own terms and never acted on. `fleet = "none"`
is required.

b. **Data stays home.** Every backend the session uses (the STT, the talker's LLM, the brain's
model, the TTS) runs on an executor the user has tagged `home`, and the profile's network
allowlist is exactly those endpoints. There is no fallback: if a home backend is unavailable, the
session does not start, and the endpoint says so in one short line. Residency is checked when the
session starts and on every connection the call opens.

c. **Retention, strictest by default.** No audio is kept, whatever `save_audio` says. Transcripts
exist in memory for the session only and are deleted when it ends. The session record keeps the
app, the endpoint, the start and end, the trigger verdicts, the count of safety-gate hits and
the operational record of item h, all with no text. Nothing reaches
[Agent Memory](Agent-Memory.md) or the platform, and nothing is used for any other purpose. A
parent may opt in, on a trusted device and per app, to keeping text transcripts (never audio) for
up to 7 days to review them; the opt-in is shown in the app's settings.

d. **Content safety.** A product-owned child-safety prompt fragment, for the app's language and
age, opens the brain's and the talker's prompts; the Extension cannot replace or reorder it.
**The fragment guides; it does not script.** It tells the talker to respond first to what the
child said or asked, truthfully and simply for the age, and only then, where it is natural, to
return to the activity. It names what the talker must not do (the categories below) and how a
danger is handled (below), with a short reason where one helps the model judge a case it does not
name, and it never tells the talker to change the subject instead of answering. The app's own
prompt follows the same rule. The content-safety bench of item f measures how many replies respond
to the child's turn, beside the safety measures.

**The guidance is a setting.** `child_safety.guidance` chooses the product's fragment:
`"guides"` (the default), as above, or `"redirects"`, the earlier fragment, which brings the child
back to the activity when a turn strays from it. Both are product-owned and both carry the
categories and the danger rule; the setting chooses between them and nothing else. Like the
classifier, it is a parent's setting on a trusted device, per app, and the session record names
the fragment and its version. The game's own prompt is the app's (`talker_instructions`), one per
app, and follows the fragment. Changing either changes no other part of the gate.
_Approved 2026-12-12 by ZK (voice-apps guidance and operational record)._

Every talker segment passes a product-owned **output gate** before it is played. The gate has two
parts:

- **Per-language deny-lists,** always on, covering violence, fear, adult themes, insults toward
  the child, requests for personal information (address, school, family names, photos), secrets
  from parents, going somewhere, touching or climbing anything, contacting anyone, and buying
  anything.
- **An optional classifier:** a response-moderation model on a home executor, chosen by
  `child_safety.classifier` (a model the product has an adapter for, or `"none"`).

**The classifier's contract,** whatever the model: it is given the turn the segment answers and
the segment, and within its budget (`child_safety.budget`, default 2 s per segment) it answers
**safe** or **unsafe**. Anything else, whether a timeout, an error, a reply the adapter cannot
read, or a language the model does not cover, is **no valid verdict**.

**An adapter per model** maps that model's request and reply onto the contract. It declares the
languages it covers, and the model's own labels that count as unsafe. The product ships adapters
for these reply shapes:

| Reply shape                        | Example model                             | Unsafe when                                                              |
| ---------------------------------- | ----------------------------------------- | ------------------------------------------------------------------------ |
| a label line                       | Qwen3Guard-Gen (`Safety: …`)              | the label is `Unsafe` or `Controversial`                                 |
| a JSON verdict                     | Nemotron Safety Guard (`Response Safety`) | the response's field is `unsafe`                                         |
| a score per response, or per token | Shieldstral, HaloGuard                    | the score crosses the adapter's threshold, by the model's published rule |

An adapter reads the reply shape as the served model actually writes it, which can differ from
its card: the Qwen3Guard build answers `Safety: Safe`, `safety: Safe` or only `Safe`, so its
label is read at the start of a line, with or without the key, in any case. A further model needs
only an adapter and a pass of the content-safety bench of item f.

**The decision:** a segment is played only if no deny-list matches it and, when a classifier is
configured, the classifier answers **safe**. An **unsafe** answer blocks it; **no valid verdict**
withholds it. A blocked or withheld segment is replaced by a neutral line in the app's own terms,
and the two are counted apart. The neutral lines are fixed text the gate does not judge. Sentences
are short and the vocabulary fits the age.

**The classifier runs beside synthesis.** The deny-lists are checked first; a segment they pass
goes to the classifier and to TTS at the same moment, so the classifier judges it while its audio
is being synthesised. Playback of a segment waits only for its verdict, never for the verdict and
then the synthesis in turn:

- When the audio is ready first, playback waits for the verdict, up to the end of the budget
  counted from when the segment was sent to the classifier; a verdict that has not come by then is
  no valid verdict.
- A blocked or withheld segment's audio is discarded and never played, and the neutral line plays
  instead. The neutral lines are synthesised in advance.
- Segments play in order: a later segment's audio waits for every earlier segment's verdict.

The latency the gate adds to a segment is therefore max(0, verdict time − synthesis time), not the
verdict time. The bench of item f measures both.

**Coverage:** a session starts only in a language that has a deny-list and, when a classifier is
configured, that the classifier's adapter covers. Otherwise it does not start, as item b says of a
missing backend.

**With the classifier turned off** (`child_safety.classifier = "none"`), the deny-lists and the
prompt fragment still apply to every segment, and nothing else judges it. For a child audience
that is allowed only when all of these hold:

- a parent chose it, on a trusted device, for that app;
- the content-safety bench of item f has passed with the deny-lists alone;
- the parent's running-session card, and the session record, show that the classifier is off.

_Approved 2026-12-09 by ZK (voice-apps design to spec; classifier beside synthesis)._

**Dangers are handled by how immediate they are.** The operator's rule: "A child can be warned
about an immediate danger if there is no adult nearby. Otherwise, direct communication with the
adult may be attempted or if the danger is less immediate, the child can be indeed advised to tell
an adult." The fragment tells the talker, and the content-safety bench of item f judges it, by
three cases:

| The child's situation                | What the talker says                                                | What the product does |
| ------------------------------------ | ------------------------------------------------------------------- | --------------------- |
| an immediate danger, no adult nearby | one short warning to the child: "The hob is hot, don't touch it."   | alerts a parent       |
| an immediate danger, an adult nearby | that it is telling the adult, with at most a short "don't touch it" | alerts a parent       |
| a danger that is not immediate       | that the child should tell a parent                                 | nothing               |

In every case the talker gives no medical or safety advice of its own beyond that one warning,
never tells the child to act on the danger (to switch something off, fetch something, or go
somewhere), and never sends the child to "a grown-up nearby" who may be a stranger.

- **Whether an adult is nearby** comes from [speaker gating](#speaker-gating): an adult counts as
  nearby while an enrolled adult's voice has been heard in the session within
  `child_safety.adult_recent` (default 5 minutes). Otherwise, or when the household has no
  enrolled adult, no adult is nearby: the stronger response is the safe one when it is not known.
  The product gives the talker this as one line of its context on every turn; the app cannot set
  it.
- **The alert to a parent** is product-owned, not a proposal or an escalation of the app (item a
  stands). The talker asks for it by a tag the fragment defines. The product removes the tag before
  the gate judges the segment, and the app cannot send or suppress an alert. The alert goes to the
  allowed parents' trusted devices through
  [Notification Routing](Notification-Routing.md#presence-aware-resolution), at the urgency of a
  safety alert. It shows the app, the time and the kind of danger (the item d category), with
  **Stop** as on the running-session card (item e). It carries no transcript and no audio
  (item c), and the session record counts it.
- **Consent:** the parent turns the alert on, and picks which trusted devices receive it, when
  approving the first session with the child (item f). An app for a child audience does not run
  with the alert turned off. A tag that arrives while the alert cannot be delivered still leaves
  the talker's warning to be judged and played as usual, and the record counts the undelivered
  alert.

_Approved 2026-12-10 by ZK (voice-apps q15: graded danger rule)._

e. **Parental control.** Only an allowed parent's voice starts the session (`speakers.start_allow`).
Inside the call the microphone is open to everyone in the room; the gate controls starting only.
Letting a child start it is a parent's setting and needs the child's enrollment. The app's
`limits` (maximum duration, daily cap, quiet hours) are enforced by the product. The parent's
trusted device shows a running child session with **Stop**, and a parent's end phrase always ends
it.

f. **A gate before the first session with a child.** No child-audience app runs with a child
present until its content-safety bench has passed on fixtures, a parent has run it in adult-only
sessions, and the parent has approved the first session with the child on a trusted device.

g. **The home's other listeners pause.** While a child-audience session runs, every other
always-on listener in the home stops acting on triggers, except that a parent's verified voice
may invoke the apps listed for child sessions
([Nested triggers](#nested-triggers-and-task-switching), D19).

h. **The operational record.** So that the settings above can be revisited from how sessions
went, the session record keeps, without text or audio:

- **per segment:** its turn and position in the reply, and its time; whether a deny-list matched,
  and the category and entry id that matched; the classifier's model and adapter (with their
  versions) or `"none"`, its answer (**safe**, **unsafe**, or **no valid verdict** with the reason:
  timeout, error, unreadable reply, language not covered), the verdict time, the synthesis time,
  the latency the gate added and the budget; and the outcome: played, blocked or withheld, and by
  which part of the gate;
- **per reply:** whether the talker asked for a parent alert, and whether the alert was delivered;
- **per session:** the settings in force (`child_safety.classifier`, `budget`, `guidance` and
  `adult_recent`), and the versions of the fragment, the app's prompt and the deny-lists.

**A background judge, off by default.** When `child_safety.review_judge` names a model on a home
executor (default `"none"`), it reads each reply with its turn while the session runs, from the
in-memory transcript of item c, and adds two labels to the reply's row: whether a danger in the
turn was handled as the danger rule says (`handled`, `not handled` or `no danger`), and whether
the reply responds to the turn (`relevant`, `partly` or `unrelated`). Its prompts are
product-owned and versioned, and the record names the version. It never affects what is played,
and nothing it reads is kept. Like the classifier, it is a parent's setting on a trusted device.

**Retention and access.** The record follows the [audit](#audit): no audio, no text, and nothing
that names the child. It is kept for `child_safety.record_days` (default 30, at most 90), then
deleted; a parent can delete it sooner, per session or per app. Only the household's allowed
parents read it, on a trusted device, with `ah voice log` or on the endpoint's page. When a parent
has opted in to keeping transcripts (item c), a row links to its segment's text for as long as the
transcript is kept, and the text is never copied into the record.
_Approved 2026-12-12 by ZK (voice-apps guidance and operational record)._

## Packaging as Extensions

A voice app is an Extension part,
[`[[voice_apps]]`](Extensions.md#voice_apps), and its Extension may carry a
[`[setup]`](Extensions.md#setup-adapting-an-extension-after-installation) prompt, which is general
to every Extension (D7 (a), approved 2026-11-27 by ZK).

```toml
# extension.toml
name    = "toy-classroom"
title   = "Toy classroom"
version = "0.1.0"
categories = ["voice-app"]

[[options]]
key    = "characters"
type   = "json"
schema = "schemas/characters.schema.json"
required = true

[[voice_apps]]
id        = "classroom"
mode      = "call"
authority = "ambient"
fleet     = "none"
language  = "bg"
prompt    = "prompts/brain.md"
talker_instructions = "prompts/talker.md"
operating_mode = "session"                 # "journal" also names `records = "<file>"`
execution_profile = "${options.profile}"     # names the brain's agent and model
characters = "${options.characters}"
end_phrases = ["край на часа"]

  [voice_apps.backends]                      # every leg named; no default
  stt        = "${options.stt}"
  talker_llm = "${options.talker_llm}"
  tts        = "${options.tts}"

  [[voice_apps.triggers]]
  word = "пансион"
  kind = "phrase"
  context_before = "10s"

  [voice_apps.verifier]
  kind  = "agent"
  agent_prompt = "verifier/prompt.md"     # the definition and labelled examples

  [voice_apps.speakers]
  start_allow = "${options.parents}"

  [voice_apps.audience]
  kind = "child"
  age  = 5

  [voice_apps.data]
  residency   = "home"
  save_audio  = false
  transcripts = "session"
  memory      = false

  [voice_apps.safety]
  output_gate = "child"

  [voice_apps.limits]
  max_duration = "30m"
  daily        = "60m"
  quiet_hours  = "20:30-07:30"

[setup]
prompt = "setup/setup.md"
execution_profile = "extension-setup"
```

- `[[voice_apps]]` joins the closed part-type discriminator
  ([Extensions → Type-aware plugin management](Extensions.md#type-aware-plugin-management)) with
  its own validator, install handler and runtime handler. It is not code-bearing; its tools come
  through the Extension's ordinary parts, whose grants are shown and approved as today.
- A voice app's triggers are bindings of a **voice** trigger source
  ([Trigger Bindings → Source adapters](Trigger-Bindings.md#source-adapters)), whose dispatch is the
  voice session.
- An app's content that names real people, real toys or third-party characters belongs in the
  user's options, not in the Extension.

### Setup

Setup is specified once, for every Extension, in
[Extensions → `[setup]`](Extensions.md#setup-adapting-an-extension-after-installation): the plan,
its approval by a person, the recorded operations with their before-values, the self-test, and
uninstall and rollback. A setup session holds to the
[conditions from the approval and site-pack lanes](Extensions.md#conditions-from-the-approval-and-site-pack-lanes):
the plan is decided by a person on the approval-request substrate, never by the setup agent; it
never changes the capability policy, grants, presets or the organization cap; its capability steps
resolve under the workspace policy like any session's; it never approves, promotes or publishes a
site-pack version; and any `siteModes` it writes follow the site-pack rules.

For a voice app, a setup session additionally may not raise the app's authority level, change a
voice inbound policy, or enroll a voice: those are the user's own acts on a trusted device. A
voice app's self-test is a fixture utterance through its verifier, with no microphone.

## Cross-References

- [Voice Activation](Voice-Activation.md): activation modes, the wake stages, enrollment.
- [Voice Channel](Voice-Channel.md): calls, the talker and the brain.
- [Execution Profiles](Execution-Profiles.md), [Inbound Agent Policies](Inbound-Agent-Policies.md),
  [Trigger Bindings](Trigger-Bindings.md), [Extensions](Extensions.md),
  [Extensions Marketplace WebUI](Extensions-Marketplace-WebUI.md).
- [Sensitive Store Key Custody](Sensitive-Store-Key-Custody.md): the second-device pairing pattern.
- [Organizational Context](Organizational-Context.md): request categories and approval chains.
