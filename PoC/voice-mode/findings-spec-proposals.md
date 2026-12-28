# Spec changes from the voice prototypes (VMP-M11)

Nine changes to `specs/Voice-Channel.md` (SP1-SP5) and
`specs/Voice-Backend-System.md` (SP6-SP9) that the findings in
[README.md, "Findings (VMP-M11)"](README.md#findings-vmp-m11) support. All
nine were **approved 2026-11-17 by Zahary Karadjov**, and each is applied to
its spec in its own commit, named in its status below and in VMP-M11's
`*** Spec Changes` entries in the plan
(`milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org`). The specs are
now the authority for this text; this file keeps, for each change, the text it
replaced and the finding behind it.

"Finding N" refers to "What the measurements show" in the findings section.
"Current text" is the spec's text before the change. It was checked against
both specs on 2026-11-17 (agent-harbor `agents` at `8129aa93b8`); the drafts
were written against `7407f84c6`, and neither spec changed between those two
nor before the changes were applied on `06b8c0b3bd`.

---

## SP1. Voice-Channel.md, "Real-Time Manager Call Orchestration": the measured shape of the two layers

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `d47ad504cd`.**

**Current text:**

```markdown
Manager calls use a two-layer agent shape:

1. **Live Manager Responder**: a latency-optimized voice agent that owns the
   spoken turn, call state, interruptions, and user-facing answer.
2. **Manager Thinking Assistants**: background sub-agents that gather context,
   update memory/context files, inspect active Harbor state, and report concise
   findings back to the live responder.
```

**Approved text:** keep it, and add after it:

```markdown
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
```

**Finding behind it:** finding 1 (Mac mini M1 everyday; m3, Gemini Live, Grok,
ChatGPT and brain exports).

---

## SP2. Voice-Channel.md, "Persistent Voice Call Contract": turn end and a speech-to-speech live responder

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `55a9c00141`.**

**Current text** (transport contract, steps 3 and 5):

```markdown
3. Streaming VAD closes utterances as soon as speech is followed by configured
   silence or max-duration limits.
```

```markdown
5. The Manager Agent's text reply is passed through the configured TTS backend
   and emitted as an assistant-audio event for the transport to play, upload, or
   forward.
```

**Approved text:**

```markdown
3. Streaming VAD proposes the end of an utterance once speech is followed by
   the configured silence, or at the max-duration limit. A semantic turn-end
   model may retract that end (a veto) while the user's turn could still
   continue; a retraction must land before any reply audio is audible, and
   the reply it cancels is not heard. When the model holds the turn open, a
   silence fallback ends it.
```

```markdown
5. The Manager Agent's text reply is passed through the configured TTS backend
   and emitted as an assistant-audio event for the transport to play, upload, or
   forward. When the live responder is a speech-to-speech talker
   ([Real-Time Manager Call Orchestration](#real-time-manager-call-orchestration)),
   the talker's audio is the assistant-audio event, and the text it reports
   is recorded as the assistant's turn.
```

**Finding behind it:** finding 6. The prototype's veto ends the turn at the
VAD pause; Smart Turn's retractions landed at most 0.19 s after it on
Mac mini M1 (everyday) and 32-37 ms after it on Mac M4 (diagnostic: Mac M4 was not
idle), always before the talker's first audible
audio (0.61 s after `response.create`). The setting chosen for the prototype,
VAD stop 0.6 s with the veto (final since the operator's ruling of
2026-11-07, Zahary Karadjov), ends a turn 0.62 s after the end of speech
(median, Mac mini M1 everyday). Step 5 as written assumes a text reply; finding 1
and SP1 introduce a live responder that answers in audio.

The stop window is left out of the spec text on purpose: the evidence
measured `say` speech only, and no configuration met the pre-registered
bounds (13 false cut-offs at 44 mid-sentence pauses with the chosen one).

---

## SP3. Voice-Channel.md, "Live Responder Prompt Contract": snapshot and delegation

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `50508acc82`.**

**Current text** (the snapshot item and the delegation contract):

```markdown
- The current task/project/session/page/channel snapshot summary, so the first
  answer does not require a tool call for critical context.
```

```markdown
- A delegation contract: immediately assign any exploration, repository
  inspection, active task discovery, project/session discovery, or context
  gathering to asynchronous Manager Thinking Assistants instead of blocking the
  spoken turn.
```

**Approved text:**

```markdown
- The current task/project/session/page/channel snapshot summary, so the first
  answer does not require a tool call for critical context. It must fit the
  live responder's context limit; for a speech-to-speech talker, the screen
  summary goes in as a conversation item while the user is silent and the
  talker idle, not in the instructions, where each 1000 tokens delayed the
  first reply by about 0.4 s in the prototypes. (MiniCPM-o 4.5 on a 24 GB
  GPU answered reliably with up to about 4000 tokens of context.)
```

```markdown
- A delegation contract: immediately assign any exploration, repository
  inspection, active task discovery, project/session discovery, or context
  gathering to asynchronous Manager Thinking Assistants instead of blocking the
  spoken turn. The live responder must not state facts about the user's work,
  repositories, tasks or sessions that are neither in its prompt nor in a
  finding; it acknowledges the request in one short sentence and waits for
  the finding. An instruction in the prompt is not enough to meet this: the
  implementation must test it on spoken workspace questions.
```

**Findings behind it:** finding 7 (context limit; context cost, Mac M4 idle) and
finding 4: in 6 of 18 VMP-M5 runs (Mac mini M1 everyday) the talker answered a
workspace question itself, wrongly, although its instructions said "Never
guess facts about the user's work, files, repositories …".

How to meet the delegation requirement is not decided by the evidence (only
the instruction was tested); the proposal states the requirement and the test
only.

---

## SP4. Voice-Channel.md, "Manager Thinking Assistant Contract": pre-fetched facts, delivery and route

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `0361f1f8d6`, with the operator's answer to its open question.**

**Current text:**

```markdown
Thinking assistants are background Manager Agent workers scoped to a live call.
They do not speak to the user directly unless the live responder explicitly
forwards a finding. Each assistant receives a narrow objective, tool permissions,
deadline, and reporting cadence.
```

**Approved text:** keep it, and add after it:

```markdown
Each assistant's first prompt carries the workspace facts a spoken question
most often needs, gathered before the question: at least the workspace's
repositories and the branch each is on. In the voice prototypes this took a
workspace question from a median of 29.3 s ("which branch is the platform
repo on") and 33.7 s ("which repositories are in this workspace") to 2.6 s
and 3.8 s: one model request and no tool call, where without the facts the
agent made 2-15 model requests and 2-23 tool calls.

A finding is delivered to the user as soon as the user is not speaking. It
must not wait for the live responder to finish a reply that only holds the
turn. In the prototypes, with pre-fetched facts, findings were ready 2.3-3.9 s
after the end of speech and heard 4.7-19.9 s after it, because they waited
for the talker's own reply to end.

Assistants run as agent sessions that Agent Harbor starts through its ACP
server, with the same account selection as any other session
([ACP.md](ACP.md), "Credentials").
```

**The operator's answer to its open question** (how a finding reaches the
user while the live responder is still speaking; the prototypes measured none
of the ways): "(b) holding replies are limited to one short sentence, so the
finding follows quickly without cutting anything" (decided 2026-11-17 by
Zahary Karadjov). The applied text says so: its second paragraph reads "It
must not wait long behind a reply that only holds the turn: a holding reply
is limited to one short sentence, so the finding follows it quickly and
nothing is cut off (decided 2026-11-17 by Zahary Karadjov)", in place of "It
must not wait for the live responder to finish a reply that only holds the
turn", which (b) would contradict.

**Findings behind it:** finding 2 (VMP-M5: early partials sent the request
about 2.2 s sooner but did not bring the answer sooner, late / early / early
with pre-fetched facts 29.3 / 51.2 / 2.6 s and 33.7 / 87.8 / 3.8 s, because
the agent's own search varies far more; pre-fetched facts did help), finding 3
(the delivery wait, 1.81-13.73 s in five of six runs, from the brain export's
per-run records) and finding 9 (the route through `ah acp` added 0.02-0.11 s).
All Mac mini M1 everyday, 2026-11-14.

Early partials are left out of the applied text: the evidence does not
decide them (finding 2; no late-with-facts variant was run).

---

## SP5. Voice-Channel.md, "Transcription Pipeline", Stage 1: the on-screen identifiers as the ASR prompt

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `99904a3706`.**

**Current text:**

```markdown
Raw audio to text. The ASR engine produces the best-effort transcription without domain knowledge.
```

**Approved text:**

```markdown
Raw audio to text. The ASR engine produces the best-effort transcription.
When screen context is captured, the identifiers on screen are passed as the
transcription `prompt` ([`TranscriptionOptions`](#abstract-transcriptionprovider-trait)),
so that identifiers the user reads aloud come back as written. In the voice
prototypes this cut the exact-identifier word error rate from 0.74 to 0.49 on
40 identifier-heavy utterances, with no measurable latency (0.261 s without
the prompt, 0.262 s with it); identifiers from another screen changed
nothing. Recall of the identifiers was still 0.27, so Stage 2 remains needed.
```

**Finding behind it:** finding 8 (WER: the Mac M4 and Mac mini M1 exports give the
same transcripts; latency: Mac mini M1 everyday, 2026-11-06). The section
"The name in the correction and intent pass" already says the names SHOULD go
in the prompt and cites VMP-M6; this states the general rule.

---

## SP6. Voice-Backend-System.md, "Official API Backends": what was measured

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `8806af643f`.**

**Current text:**

```markdown
### Official API Backends

Official ASR, TTS, and realtime APIs may be supported as another backend family.
They are useful as baselines and for teams that prefer contractual APIs, but they
are not the primary design assumption.
```

**Approved text:** keep it, and add:

```markdown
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
```

**Finding behind it:** finding 5 (Gemini Live export; m3 export; plan
VMP-M8).

---

## SP7. Voice-Backend-System.md, "Web Interface Grounding": the 2026-11-17 observations

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `bc5eb7b795`.**

**Current text** (ChatGPT row, "Current grounding", last sentence):

```markdown
Observed 2026-11-03 (VMP-M7), before the end-user posture (2026-11-16) and not re-observed since: `chatgpt.com` served a bot-challenge page to a headless Chromium that did not hide automation, and sent a headed one to `/auth/login` with the session store `ah ask`'s engine uses.
```

**Approved text:**

```markdown
Observed 2026-11-03 (VMP-M7), before the end-user posture (2026-11-16): `chatgpt.com` served a bot-challenge page to a headless Chromium that did not hide automation, and sent a headed one to `/auth/login` with the session store `ah ask`'s engine uses. Observed 2026-11-17 (VMP-M7) in the installed Google Chrome in the end-user posture: signed in, no challenge; voice mode starts from "Start Voice" and ends with "End Voice"; the page shows no transcript during voice mode; 9 of 9 spoken turns answered, first audible reply 1.58-2.96 s (median per utterance, on the operator's desktop under its everyday load). A message typed during voice mode was not verified: no text box was visible after the spoken reply.
```

**Current text** (Grok row, "Backend stance"):

```markdown
`browser-text-chat` is high priority. `browser-voice-dialogue` works on grok.com through the fake microphone and the in-page output tap (headless); usage-limit UI remains to be validated.
```

**Approved text:**

```markdown
`browser-text-chat` is high priority. `browser-voice-dialogue` works on grok.com through the fake microphone and the in-page output tap, in the end-user posture (installed Google Chrome, offscreen window; 2026-11-17: 9 of 9 turns, first audible reply 1.08-1.64 s median per utterance, on the operator's desktop under its everyday load), and a message typed during voice mode joins the conversation (verified 2026-11-03, 2026-11-15 and 2026-11-17); usage-limit UI remains to be validated.
```

**Current text** (Gemini row, "Current grounding", last sentence, and "Backend stance"):

```markdown
The existing Gemini adapter docs cover text chat, file upload, model/mode controls, deep research, and microphone selector assumptions.
```

```markdown
`browser-text-chat` is high priority. `browser-voice-dialogue` should target Gemini in Chrome first; it is distinct from ordinary `gemini.google.com` automation, and page-level automation cannot reach browser UI, so whether the web app itself offers Live must be probed live.
```

**Approved text:**

```markdown
The existing Gemini adapter docs cover text chat, file upload, model/mode controls, deep research, and microphone selector assumptions. Observed 2026-11-17 (VMP-M7) on a signed-in `gemini.google.com` in the installed Google Chrome, in the end-user posture: the page offers no Live or voice-conversation control, only "Dictate" (dictation into the text box).
```

```markdown
`browser-text-chat` is high priority. `browser-voice-dialogue` should target Gemini in Chrome first; it is distinct from ordinary `gemini.google.com` automation, and page-level automation cannot reach browser UI. Probed live on 2026-11-17, the signed-in web app offers no Live control, so `browser-voice-dialogue` is not available on `gemini.google.com`; Gemini Live is reached through the official API backend ([Official API Backends](#official-api-backends)).
```

**Finding behind it:** the Grok and ChatGPT exports of 2026-11-17 and plan
VMP-M7 ("Grok rerun and ChatGPT on Mac mini M1 (2026-11-17)"); for Gemini, plan
VMP-M7 ("Gemini O1: a same-browser sign-in (2026-11-17)"): under option O1,
chosen 2026-11-17 by Zahary Karadjov, the operator signed a managed profile
in, and on a per-run copy the voice browser found the page signed in with no
Live control. The operator's terms for O1 make that the finding, with no
workaround. The rows still describe ChatGPT as last seen on 2026-11-03,
Grok as headless, and Gemini's web app as not yet probed for Live.

---

## SP8. Voice-Backend-System.md, "Benchmark Harness": the latency measures and the host conditions

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `309cc1e641`.**

**Current text** (Metrics):

```markdown
- End-of-utterance latency.
- First-token and final-response latency.
```

**Approved text:**

```markdown
- End-of-utterance latency: from the true end of speech (known exactly for
  file input) to the turn end the reply follows.
- From the true end of speech to the first audible reply (the first 20 ms
  window above a fixed level), and to the thinking assistant's finding being
  audible. Both are measured per run, and reports give medians with their
  spread.
- First-token and final-response latency.
```

and add after "Reports should be machine-readable JSON plus a compact
Markdown summary.":

```markdown
Every latency report records the load of each host on the path before and
after every run, and says under which condition it was taken (an idle host,
a stated everyday load, or diagnostic). Figures taken under different
conditions are not compared without saying so.
```

**Finding behind it:** the whole VMP campaign. The Mac M4 idle runs could rarely
be taken (Mac M4 was never idle for VMP-M5, nor for VMP-M3's rerun), and the
operator moved the benches to Mac mini M1 as everyday-use figures (decided
2026-11-04 by Zahary Karadjov). The two latency measures are the ones
VMP-M11's table needs; the second was available only from the brain
bench's per-run records.

---

## SP9. Voice-Backend-System.md, "Local Backend Guarantee": the local talker is not measured

Status: **Approved 2026-11-17 by Zahary Karadjov; applied in `5d92422d5a`.**

**Current text** (end of the section):

```markdown
The detailed local backend implementation plan is tracked in
[Voice Local Backends Milestones](../milestones/Voice-Local-Backends.milestones.md).
```

**Approved text:** add before it:

```markdown
A local speech-to-speech live responder has not been measured. The voice
prototypes have one (LFM2.5-Audio-1.5B on MLX). Its one latency run on the
operator's desktop was stopped after the first turn, because loading the
model left the desktop short of memory and macOS grew its swap. Before a
local live responder is offered, its time from the end of speech to the
first audible reply is measured as the self-hosted and cloud paths were, on
a host that can hold the model.
```

**Finding behind it:** the table's "local" row. The local preset was run
once on Mac mini M1 (Q-local, 2026-11-17; latency/README.md, "Local talker on
Mac mini M1 (Q-local)"): one turn, end of speech to first audible reply 1.46 s
(n = 1), then the run stopped under the operator's terms because macOS added
a swap file. The operator accepted "not measured" as the findings table's
local row (decided 2026-11-17 by Zahary Karadjov). That decision settles the
table, not the requirement: SP9 is where the requirement is carried forward,
and since its approval the spec holds it.
