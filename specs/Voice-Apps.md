---
title: Voice Apps
status: Draft
last_updated: 2026-12-10
---

# Voice Apps

<!-- cspell:words пансион Банско VAD TitaNet earcon BgTTS добре започваме играта край часа screenless unpairing Unpairing RSSI OLED Kodi Onkyo ISCP SSAP eiscp Integra SSDP COPPA -->

> **Status:** ☐ Planned, not implemented. Approved by ZK: the model, the trigger pipeline, speaker
> gating, voice endpoints, Extension packaging with a setup prompt, characters and child audiences
> (2026-11-27, voice-apps q2: D1–D3, D5–D7, D11, D13–D17); the authority levels (D10), nested
> triggers (D18) and endpoint health (2026-11-27, voice-apps q5); where a phone's endpoint mode lives
> (D9, 2026-11-27, mobile-pwa q2); the child-session exception (D19) and the desktop's always-on
> Manager wake (D4) (2026-11-29, voice-apps q3); the general display takeover, spoken lines,
> [Endpoint configuration](#endpoint-configuration) and the endpoint's surface object (2026-11-30).
> The implementation plan is [2026-11-27-Voice-Apps](../milestones/2026-11-27-Voice-Apps.milestones.org).
> Proposed, not approved: the rows of [Threats and Privacy](#threats-and-privacy) and the text
> they point to, marked _Proposed_ where it stands (security and privacy findings of 2026-12-10).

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
- **`journal`:** the app's sessions are operated with the Manager's journal and fork-on-input
  machinery: a seeded context with a journal, and short-lived forks that process each input. That
  machinery is specified once, in [Manager Agent](Manager-Agent.md) (the three-part context, FM-AREQ22;
  journal scoping, FM-AREQ23; event forks, FM-AREQ25; how a session is made from the seed), and is
  not restated here.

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

- **A `not` verdict:** the hub discards the excerpt and its transcript at once. It keeps a counter
  row (app, endpoint, time, verdict, verifier id) with no audio and no text.
- **A `real` verdict:** the excerpt becomes the session's first input, under the voice artifact
  retention of [Voice Activation → Configuration](Voice-Activation.md#configuration), or under
  [Child audiences](#child-audiences) when the app declares one, and under h of it while a child
  profile is active on the endpoint (_Proposed (#139a)_).
- **An unreachable hub:** the endpoint drops the hit and keeps no queue.

A capable endpoint may run the STT and the verifier itself; nothing then leaves it until a `real`
verdict.

### Endpoints too slow for a spotter

An endpoint that cannot run the keyword spotter in real time beside its other work may run only
the VAD, in **VAD-forward mode**. Each speech segment it detects goes over the same paired,
encrypted link to the hub. The hub runs the spotter on it, and on a hit cuts the excerpt from the
segments it holds, exactly as the endpoint would have.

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
  input never carries the user's full authority, whatever the speaker gate says. Nor does it ever
  go ahead without a confirmation: `auto_submit` and the go-ahead-now phrases are off for it
  ([Voice Read-Back → Ambient input waits for the enrolled user](Voice-Read-Back.md#ambient-input-waits-for-the-enrolled-user)).
  _Proposed (#138)._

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
to several at once.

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
  The request goes ahead only on the user's own confirmation of that read-back: by default a
  confirm on the device, or, where the user opted in, a spoken OK that passes the user's speaker
  verification. `auto_submit` and the go-ahead-now phrases never skip it
  ([Voice Read-Back → Ambient input waits for the enrolled user](Voice-Read-Back.md#ambient-input-waits-for-the-enrolled-user)).
  _Proposed (#138)._
- **Otherwise it becomes a card:** when the device is not "at the screen" (no input within 60 s,
  or the OS session locked), or the tracker shows the user at the screen on another device, the
  request becomes a V1 proposal ([Authority levels and escalation](#authority-levels-and-escalation)).
  The spoken "OK" of the read-back never stands in for presence.
- **A presence signal never identifies who is speaking:** it allows only the desk's own read-back
  path. The speaker gate and the authority levels apply as everywhere else.
- **A child profile active on the desktop's endpoint:** the wake keeps the privacy rules of
  [Child audiences](#child-audiences) h: correction on the device with no hosted pass, no
  correction log, no collection, and no audio written. _Proposed (#139a)._

_D4 approved 2026-11-29 by ZK (voice-apps q3; the text as written)._

### Audit

Every trigger decision is recorded with the endpoint, the app, the time and the input mode; the
verifier's verdict and id; the speaker gate's result and score; the inbound policy's id and
version; and the resulting session, or the counter row. A rejected decision carries no audio and no
text.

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
none of these is not allowed. The indicator shows whenever the endpoint captures, not only while
its always-on switch is on, and an endpoint that cannot show it does not capture: a device whose
indicator is its screen captures nothing while the screen is off, and says so in its heartbeat
([Health](#health)). _Proposed (#139b)._

A phone's endpoint mode is a separate endpoint app: the Android terminal app
([Phone PWA → The Terminal App](Phone-PWA.md#the-terminal-app-android)), not the phone app or its
shell. A phone placed in a shared room holds no account, only its paired device key. How the
terminal app meets this contract on a phone (the microphone foreground service, kiosk, starting at
boot, charging) is Phone PWA's; this section holds what every endpoint must do, whatever the device.
_D9 decided 2026-11-27 by ZK (mobile-pwa q2, Decision 1)._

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
| **stopped**      | it says in its heartbeat that it does not capture, and why: for example a terminal whose screen is off                 | yes (Proposed, #139b)                       |
| **listening**    | none of the above                                                                                                      | no                                          |

Each raised state is a level-triggered notification in
[Notification Routing](Notification-Routing.md#level-triggered-condition-mirrored-notifications):
one item per endpoint and condition (`correlation_id` `endpoint:<device>:<state>`), kept current
while the condition holds and retracted when it clears. When two or more endpoints of one home
become dead within the same 90 s, they are raised as **one** item, "likely a power or network
outage", listing them (`correlation_id` `endpoint-outage:<home>`), in place of one item each. The
registry and the states are this spec's; the route to the operator is Notification Routing's.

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
  shell. The service's notification alone is not the indicator: in Lock Task the status bar shows
  notification icons only when the Device Owner keeps them, and from Android 13 an app without
  `POST_NOTIFICATIONS` has its foreground service's notification listed in the Task Manager only.
  So the terminal captures only while its screen is on and shows the listening mark, and keeps
  that notification and Android's own microphone indicator visible
  ([Phone PWA → The listening indicator](Phone-PWA.md#the-listening-indicator)).
  _Proposed (#139b)._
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

`receiver` and `tv` each hold `control`, the device's network-control protocol, and `host`. A key
the endpoint cannot honour (`takeover = ["cec"]` with no CEC adapter, `duck` with no
`receiver`) is reported on the endpoint's registry entry and skipped, so the next strategy in
the list is used. _Approved 2026-11-30 by ZK._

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
- **Barge-in:** the user's speech stops the current segment (the call's VAD policy).
- **Actions:** a character asked to do something says in words what it does. A character never asks
  for a physical action of its own accord.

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
they forbid fails validation when it is installed. Rules a to g hold for the sessions of such an
app. Rule h carries b's correction rule and c's rules for audio and logs to every app and surface
that hears an endpoint while a child profile is active on it. _Proposed (#139a)._

a. **No fleet authority at all.** The session's profile is forced to `workspace = none`; no
capabilities, credential references, MCP servers or tools; no sub-sessions;
`delivery_rights = reply_only`. The app has no proposal or escalation path: a request to do
anything outside the game is answered in the app's own terms and never acted on. `fleet = "none"`
is required.

b. **Data stays home.** Every backend the session uses (the STT, the talker's LLM, the brain's
model, the TTS) runs on an executor the user has tagged `home`, and the profile's network
allowlist is exactly those endpoints. There is no fallback: if a home backend is unavailable, the
session does not start, and the endpoint says so in one short line. Residency is checked when the
session starts and on every connection the call opens. **Correction stays on the device:** domain
correction ([Voice Transcription → Stage 2](Voice-Transcription.md#stage-2-domain-error-correction))
runs where the utterance was transcribed, with the local strategies only (1 to 3 of
[Correction Strategies](Voice-Transcription.md#correction-strategies)). The contextual pass
(strategy 4), a one-shot call to the user's agent and its hosted model, never runs for the
session, whatever `[voice.correction] contextual_pass` says. _Proposed (#139a)._

c. **Retention, strictest by default.** No audio is kept, whatever `save_audio` says. Transcripts
exist in memory for the session only and are deleted when it ends. The session record keeps the
app, the endpoint, the start and end, the trigger verdicts and the count of safety-gate hits,
with no text. Nothing reaches [Agent Memory](Agent-Memory.md) or the platform, and nothing is
used for any other purpose. A parent may opt in, on a trusted device and per app, to keeping text
transcripts (never audio) for up to 7 days to review them; the opt-in is shown in the app's
settings. **No speech is logged:** the
[correction log](Voice-Transcription.md#the-correction-log) is not written for the session,
[Real-Use Data Collection](Voice-Transcription.md#real-use-data-collection) keeps none of its
utterances, whatever `[voice.correction] log` and `[voice.collection] enabled` say, and no process
writes its audio, a transcript or a correction's text to a log, at any log level. The session
record counts the corrections per strategy, with no text. _Proposed (#139a)._

What a child-audience session keeps, and for how long (_Proposed (#139a)_):

| What                                                                                                                                               | Where it exists                                                                      | How long                                                                                                                |
| -------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| audio                                                                                                                                              | the endpoint's [rolling buffer](#the-rolling-buffer) and the excerpt, in memory only | overwritten within 30 s, or dropped when the session ends; never written, whatever `save_audio` says                    |
| transcripts, corrected text, `Correction` records                                                                                                  | the memory of the session's processes on its home executors                          | deleted when the session ends                                                                                           |
| text transcripts a parent opted in to keep                                                                                                         | the hub, under the parent's account; never audio, never `Correction` records         | at most 7 days after the session, then deleted                                                                          |
| the correction log, Real-Use Data Collection, process logs, [Agent Memory](Agent-Memory.md), the platform                                          | nothing from the session                                                             | not applicable                                                                                                          |
| the session record: the app, the endpoint, the start and end, the trigger verdicts, the counts of safety-gate hits and of corrections per strategy | the hub's session store, with no text and no audio                                   | as long as the hub keeps session records: no bound yet, an [open decision](#open-decisions-for-the-owner) for the owner |

d. **Content safety.** A product-owned child-safety prompt fragment, for the app's language and
age, opens the brain's and the talker's prompts; the Extension cannot replace or reorder it.
Every talker segment passes a product-owned **output gate** before TTS: a local classifier plus
per-language deny-lists covering violence, fear, adult themes, insults toward the child,
requests for personal information (address, school, family names, photos), secrets from
parents, going somewhere, touching or climbing anything, contacting anyone, and buying anything.
A blocked segment is replaced by a neutral line in the app's own terms and counted. The gate
**fails closed**: only a segment it allows reaches TTS. A segment it cannot judge (the classifier
is not running, times out, returns no valid verdict, or has no model for the session's language,
or that language has no deny-list) is withheld like a blocked one, and counted separately from
content blocks. The neutral lines are fixed text the gate does not judge. A session whose language
the gate does not cover does not start, as item b says of a missing backend. Sentences are
short and the vocabulary fits the age.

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

h. **A child's privacy holds for every app while a child profile is active.** A child profile is
**active** on an endpoint while a child-audience session runs in the home (every endpoint of every
room, as g counts it), and in any further case the owner adopts
([Open decisions for the owner](#open-decisions-for-the-owner), 1). While one is active,
everything that takes that endpoint's audio keeps these rules, whatever app it serves and whatever
that app's audience: the desktop's always-on Manager wake, a Manager, an app with an adult audience
or none, an app listed for child sessions (D19), and a dictation or call started on that device.

- **Audio:** an excerpt cut from the endpoint's [rolling buffer](#the-rolling-buffer), or from the
  hub's VAD-forward ring for it, is never written, whatever `save_audio` says, and is dropped with
  its `not` verdict or when its session ends.
- **Correction:** where the utterance was transcribed, with strategies 1 to 3 only; the hosted
  contextual pass (strategy 4) never runs, whatever `[voice.correction] contextual_pass` says.
- **Records of speech:** the correction log is not written, Real-Use Data Collection keeps none of
  its utterances, and no process writes its audio, a transcript or a correction's text to a log,
  at any log level, whatever `[voice.correction] log` and `[voice.collection] enabled` say.

The input a session receives (a request the user confirmed, a turn of a game) is kept under that
session's own rules; whether those may keep a child's words is part of
[open decision](#open-decisions-for-the-owner) 3. _Proposed (#139a)._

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
operating_mode = "session"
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

## Threats and Privacy

What the voice-app design must answer for the people within reach of a microphone, and where it
does. Each row names the threat, where it arises, the rule that answers it, and the acceptance
criteria that check the rule. _Proposed 2026-12-10 for the security and privacy findings of that
day; not approved._ T1 and P2 describe code that runs today, and their records name it:
[#138](../issues/2026-12-10-auto-submit-and-go-ahead-now-phrases-let-an-ambient-desk-wake-commit-without-waiting-for-ok.org)
and [#139b](../issues/2026-12-10-the-android-terminal-listens-with-its-screen-off-and-no-listening-indicator-which-voice-apps-forbids.org).
P1 has no record: no code implements a child audience, a correction log or a hosted correction
pass yet, so #139a is a rule for code still to be written.

| Threat                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Where it arises                                                                                                                                                                                                                                                                                                        | The rule                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Checked by                                                                                           |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- |
| **T1 (#138): a voice that is not the user's commits input to the fleet.** A call on a speaker, a video, a television or a visitor says the Manager's name, a request and "go ahead right away", or speaks while `auto_submit` is on, and the request reaches a waiting session or the Manager with no OK.                                                                                                                                                                                                                                                                    | the desktop's always-on Manager wake while the operator is present ([The desktop's always-on Manager wake](#the-desktops-always-on-manager-wake)); presence says that someone is at the device, never who spoke                                                                                                        | ambient input never goes ahead at once, and only the user's own confirmation of its latest read-back commits it: by default a confirm on the device, never injected input; a verified spoken OK only by the user's opt-in, within 30 s; an unconfirmed read-back expires ([Voice Read-Back → Ambient input waits for the enrolled user](Voice-Read-Back.md#ambient-input-waits-for-the-enrolled-user))                                                                                                            | the ambient gates of [Voice Read-Back → Acceptance Gates](Voice-Read-Back.md#acceptance-gates)       |
| **P1 (#139a): a child's speech leaves the home, or stays on disk.** A child-audience session's transcript goes to the contextual pass's hosted model (the user's agent's `fast` tier), and its corrections, with their original and corrected text, go to the on-disk correction log for `retention_days` (30 by default). A child heard by any other app or surface (the desktop's always-on Manager wake, an adult-audience app, an app listed for child sessions) takes the same adult path. A child's speech is a child's personal data, with COPPA and GDPR-K exposure. | [Voice Transcription → Stage 2](Voice-Transcription.md#stage-2-domain-error-correction), which every voice session uses; [Child audiences](#child-audiences) b named the STT, the talker, the brain and the TTS, but not the correction; and every app and surface that hears a child outside a child-audience session | correction stays on the device with strategies 1 to 3; no correction log, no collection and no process log carries the session's speech; the retention is stated ([Child audiences](#child-audiences), b and c); while a child profile is active on an endpoint, every app and surface that takes its audio keeps those rules for audio, correction and logs (h). How a profile becomes active, the verifier's transcript, consent and the record's retention are [open decisions](#open-decisions-for-the-owner) | P1a to P1d below                                                                                     |
| **P2 (#139b): a terminal listens and nobody in the room can tell.** The Android terminal turns its screen off seconds after it starts listening and keeps capturing. Lock Task hides the status bar's notification icons, and without `POST_NOTIFICATIONS` the microphone service's notification is listed in the Task Manager only. A guest or a child in the room cannot know that the phone listens.                                                                                                                                                                      | [Phone PWA → The Terminal App](Phone-PWA.md#the-terminal-app-android): Home turns the screen off after starting the microphone service (the operator's request of 2026-11-29), and the Device Owner keeps only the power menu in Lock Task                                                                             | the indicator shows whenever an endpoint captures ([Voice Endpoints](#voice-endpoints)): the terminal captures only with its screen on and its listening mark showing, keeps its notification and Android's microphone indicator visible, and a terminal that stops capturing is raised as **stopped** ([Health](#health))                                                                                                                                                                                        | P2a to P2d of [Phone PWA → The listening indicator](Phone-PWA.md#the-listening-indicator); P2e below |

**What remains.** T1: a recording or a close imitation of the user's voice can pass speaker
verification ([Voice Activation → Voice enrollment](Voice-Activation.md#voice-enrollment) does not
expect it to reject a replay). So the device confirm is the default
(`[voice.readback] ambient_confirm = "device"`), a spoken OK is the user's opt-in, and an OK
counts only within 30 s of the latest read-back; an unconfirmed ambient read-back expires after
120 s. A device confirm is only as good as the device's own input: where the platform cannot tell
a person's input from an agent's injected input, the confirm moves to a trusted device. P1: with a parent's
opt-in, text transcripts stay on the hub for up to 7 days; that is the parent's choice, shown in
the app's settings. A child heard outside a child-audience session takes the adult path until the
owner decides what else makes a child profile active (open decision 1). P2: the listening screen
keeps the display lit, at its lowest brightness, day
and night, which costs power and some panel wear on a phone that never leaves its charger. It
reverses the operator's request that the terminal listen with its screen off, so it waits for the
operator. A mark is shown, not explained: a guest who does not know it still has to be told what
the phone is.

### Acceptance criteria

Proposed with the rows above. T1's are the ambient gates of
[Voice Read-Back → Acceptance Gates](Voice-Read-Back.md#acceptance-gates). P2's are P2a to P2d of
[Phone PWA → The listening indicator](Phone-PWA.md#the-listening-indicator), which check the
terminal, and P2e below, which checks the hub.

- **P1a, no hosted correction for a child.** A fixture child-audience call with
  `[voice.correction] contextual_pass = true` runs strategies 1 to 3 and makes no
  `voice.contextual_pass` one-shot call: a recording stub in place of the user's agent sees none,
  and no connection leaves the session's home allowlist while it corrects. The control: the same
  fixture as an adult dictation makes one call per utterance.
- **P1b, nothing of a child's speech on disk.** The fixture's utterances carry a sentinel word.
  With `[voice.correction] log = true`, `[voice.collection] enabled = true` and logging at debug
  level, after the session ends the sentinel is in no file under the hub's and the executors'
  data, state and log directories, `voice-corrections/` and the collection directory included;
  the session record holds the counts of corrections per strategy and no text. The control: the
  same fixture as an adult dictation writes its corrections, sentinel included, to the correction
  log.
- **P1c, the parent's opt-in.** With the opt-in on, the session's text transcripts are on the hub
  with no audio and no `Correction` records, and on a fixture clock they are gone 7 days after
  the session.
- **P1d, every app keeps a child's privacy while a child profile is active.** During a fixture
  child-audience session, a parent's verified voice invokes an app listed for child sessions on
  another endpoint of the home, with `[voice.correction] contextual_pass = true` and `log = true`,
  `[voice.collection] enabled = true`, `save_audio = true` and logging at debug level. Its
  utterances carry a sentinel word. It makes no `voice.contextual_pass` call, and after its session
  ends neither the sentinel nor its audio is in any file under the hub's and the executors' data,
  state and log directories. The same holds for the desktop's always-on Manager wake and for an
  adult-audience app on an endpoint where the fixture sets a child profile active. The control:
  the same calls with no child profile active make the call and write the corrections, sentinel
  included, and the audio.
- **P2e, a terminal that does not capture is raised.** A fixture endpoint whose heartbeats arrive
  on time and say that it does not capture because its screen is off is **stopped** in the
  endpoint registry and raised to the operator as one level-triggered item
  (`endpoint:<device>:stopped`), retracted when its heartbeats say it captures again. The control:
  the same heartbeats with frames and a varying level leave it **listening**, with nothing raised.

### Open decisions for the owner

Questions the Proposed text leaves to the owner, because they are product or legal calls. Each
says what the text does until it is decided.

1. **What makes a child profile active.** Rule h names one case: a child-audience session running
   in the home. Whether anything else makes a child profile active on an endpoint is open, and so
   is the signal: a parent's setting on a trusted device (for an endpoint, a room, or the hours a
   child is at home), the speaker check matching a profile a parent enrolled as a child's (which
   would use telling household members apart for more than gating voice apps, the one use
   [Voice Activation → Voice enrollment](Voice-Activation.md#voice-enrollment) allows), or age
   estimated from a voice nobody enrolled. Until it is decided, a child heard outside a
   child-audience session takes the adult path.
2. **The trigger verifier's transcript.** An `agent` verifier reads the excerpt's transcript
   before any session exists, under the app's execution profile, and the speaker gate runs after
   it ([The Trigger Pipeline](#the-trigger-pipeline)). So a child's words can reach an adult app's
   verifier model before anything knows a child spoke. A `not` verdict keeps no text, and a
   child-audience app's profile is home-only (b), but an adult app's verifier may be hosted.
   Whether a verifier runs on home backends only while a child profile is active, or always, is
   open.
3. **Consent to the processing itself.** The parent's opt-in of c covers keeping text transcripts
   for up to 7 days. It does not cover collecting and processing a child's speech at all, which is
   the consent question of COPPA (verifiable parental consent) and GDPR-K (GDPR Article 8): who
   gives it, when (at the child's enrollment, or per app), how it is recorded, and what an adult
   app or a Manager may keep of a child's words it receives as input, which h leaves to the
   session's own rules.
4. **How long a child's session record is kept.** The record holds no text and no audio, but it is
   a child's usage: which app, where, when, for how long, and how often the safety gate fired.
   Today it is kept "as long as the hub keeps session records", with no bound. A bound, and
   whether a parent may delete the records sooner, is open.
5. **The ambient confirmation's values.** The text makes a confirm on the device the default for
   ambient input and a spoken OK the user's opt-in
   ([Voice Read-Back → Ambient input waits for the enrolled user](Voice-Read-Back.md#ambient-input-waits-for-the-enrolled-user)),
   so a user with no enrolled voice confirms on the device. A spoken OK counts for 30 s after the
   latest read-back (`ambient_ok_window_secs`), and an unconfirmed read-back is cancelled after
   120 s (`ambient_pending_secs`). Both are proposed values, not measured ones, for the owner to
   set.
6. **Voice-app sessions.** `auto_submit` and the go-ahead-now phrases are off inside a voice app's
   own sessions too, because what their microphones hear is ambient. Whether an app may let a turn
   go ahead at once (a game's turn, say) is open; until it is decided, they stay off.
7. **A contextual pass inside the home, for a child.** Rules b and h forbid strategy 4 even when
   its model runs on the user's own hosts, as the prototype's does
   (`PoC/voice-mode/correction/contextual_pass.py`, a self-hosted model). Whether a home-only
   contextual pass may run for a child is open; until it is decided, it never runs.
8. **The terminal's screen.** [Phone PWA → The listening indicator](Phone-PWA.md#the-listening-indicator)
   reverses the operator's approved request that the terminal listen with its screen off (made
   2026-11-29, approved 2026-12-01): it listens only with its screen on and dimmed. The
   alternative is a dark screen with another indicator that everyone in the room can always
   perceive, such as a light or a periodic tone. Until the owner decides, the approved text
   stands, and so does the terminal's screen-off listening, which the #139b record describes.
9. **Two inferred Android points.** That a Device Owner may grant `POST_NOTIFICATIONS` to its own
   app, and that Android's microphone indicator shows in Lock Task, follow from Android's
   documentation and source, but no page says them. P2c checks both on each phone model before
   it serves as a terminal; whether that is enough to proceed is the owner's call.
10. **Who plans the code.** #138's fix is planned as STL-M23 in
    [the Slint tray plan](../milestones/2026-11-18-Slint-Tray-and-Launcher.milestones.org). The
    terminal's changes for #139b (P2a to P2d) and the hub's check (P2e) have no milestone yet.
    #139a has no issue record because no code implements a child audience yet, so its rules (P1a
    to P1d) bind code that no plan builds. Which plans carry them is open.

## Cross-References

- [Voice Activation](Voice-Activation.md): activation modes, the wake stages, enrollment.
- [Voice Channel](Voice-Channel.md): calls, the talker and the brain.
- [Execution Profiles](Execution-Profiles.md), [Inbound Agent Policies](Inbound-Agent-Policies.md),
  [Trigger Bindings](Trigger-Bindings.md), [Extensions](Extensions.md),
  [Extensions Marketplace WebUI](Extensions-Marketplace-WebUI.md).
- [Sensitive Store Key Custody](Sensitive-Store-Key-Custody.md): the second-device pairing pattern.
- [Organizational Context](Organizational-Context.md): request categories and approval chains.
