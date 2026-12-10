---
title: Voice Read-Back and Confirmation
status: Draft
last_updated: 2026-12-10
---

# Voice Read-Back and Confirmation

<!-- cspell:words ASR TTS -->

> **Status:** ☐ Planned. [Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user)
> and the parts of other sections that point to it are Proposed (security finding #138,
> 2026-12-10) and not approved.

## Summary

Voice input is committed only after the user confirms what the system understood. After
transcription and correction, Agent Harbor produces a **read-back** — the corrected text, every
correction marked, and one sentence saying what will be done with it — shows it, speaks it or
both, and waits for the user's OK, a spoken or typed correction, or cancel. Calls use the same
read-back for their decisions.

_Approved 2026-11-21 by ZK._

## Goals

- Nothing from voice input is committed without the user's OK on its read-back, unless
  `auto_submit` is set for that surface, or the user closed the dictation with a go-ahead-now
  phrase ([Closing phrases](#closing-phrases)). Neither exception applies to ambient input, which
  is committed only on the enrolled user's confirmation
  ([Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user)).
  _Proposed (#138)._
- A keyboard path to edit and confirm the read-back, always: voice is never the only way.
- Read-back latency measured, from the true end of speech to the read-back shown and to its first audible sample.

## Non-Goals

- What OK commits, and where it goes: see [Voice Dictation Intents](Voice-Dictation-Intents.md).
- Transcription and correction: see [Voice Transcription](Voice-Transcription.md).

## What Is Read Back

The corrected text verbatim, each changed span marked from its `Correction` record
(`original_text`, `corrected_text`, `confidence`, `source`,
[Voice Transcription → Stage 2](Voice-Transcription.md#stage-2-domain-error-correction)); a
correction whose confidence is below the threshold is asked as a question ("ACP bridge, or ACP
adapter?") instead of being applied. And the understood action: for feedback, the number of items
and their anchors; for a new task, project or spec, the draft's kind, target and title. Where a
screen is present the read-back is shown. With `spoken = "always"` its action, the `understood`
sentence, is also spoken; the text is not. Where none is (a voice
memo, a channel message), the action and the text are spoken or sent as a message. Spoken parts
use the TTS content adaptation ([Voice Backend System](Voice-Backend-System.md)): identifiers are
spelled or pronounced from the vocabulary, code is never read aloud.

_Approved 2026-11-26 by ZK (S-1, G1)._

**A call's verdict** ([Voice-Channel.md → The Prepared Call](Voice-Channel.md#the-prepared-call))
is read back on a surface with no screen, and on a large screen
([Voice-Channel.md → The verdict, by surface](Voice-Channel.md#the-verdict-by-surface)). What is
spoken is short: the question in a few words, the decision, then each condition and open item in
one sentence each. A low confidence is said first ("I'm not sure I understood this one"). It ends
with "Confirm, change, or discard?". The answer is parsed as any read-back answer
([Answering a Read-Back](#answering-a-read-back)):

- confirm words confirm it;
- a correction ("change it to Friday", "not Alice, Bob") amends the verdict, and the amended
  verdict is read back again;
- "discard" or "drop it", alone, discards it: the record is kept and nothing is relayed;
- "later" leaves it to confirm, as an inbox item.

Doubt never confirms and never discards. A confirm or a discard is followed by "Done. Say undo to
take it back", and "undo" within 10 s reverses it.

_The call's verdict: approved 2026-11-30 by ZK (call-surfaces q4)._

## When the Read-Back Comes

After the end of the user's input, not after every pause. How the input ends depends on
what is being said:

- **Calls and other short inputs** (a call's decisions, an answer to a read-back, a spoken
  command): the surface's explicit end, or a silence of `end_silence_ms`, whichever comes
  first. `end_silence_ms` is 1500 ms: in VUC-R2 (an Apple M1 Pro laptop under everyday load, 2026-11-22) it was the smallest
  value at which none of the 44 mid-sentence pauses of the call corpus ended the input (11
  of 44 did at 1000 and 1250 ms), for a wait of 1.53 s after a true end (median).
- **Dictation** (review feedback for a waiting session; a task, project or spec): no
  silence ends it. Thinking pauses of 1-3 s ended the input early at every value from 1000
  to 3000 ms in VUC-R2 (64 of 80 at 1500 ms, 16 of 80 at 3000 ms). It ends on the activation
  mode's explicit end (key release, a second press, a button), or on a spoken **closing
  phrase** (below).

### Closing phrases

A dictation ends when the user says one of three kinds of closing phrase:

| The user says (defaults)                                                                                                                                                          | Kind          | What happens                                                                                                                                                                |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| "go", "go ahead", "done", "that's it" (`end_commands`)                                                                                                                            | end           | the dictation ends; `auto_submit` decides what follows                                                                                                                      |
| "go ahead right away", "go ahead without confirmation", "go ahead without confirming", "do it right away", "no need to confirm" (`immediate_phrases`)                             | go ahead now  | the dictation ends and goes ahead without waiting for OK, whatever `auto_submit` says; for ambient input, a plain end ([below](#ambient-input-waits-for-the-enrolled-user)) |
| "ask for confirmation before sending", "ask for confirmation before executing", "ask for confirmation first", "ask me before sending", "confirm with me first" (`review_phrases`) | confirm first | the dictation ends and its read-back waits for OK, whatever `auto_submit` says                                                                                              |

A closing phrase counts only when all of these hold; otherwise its words are dictated
text:

1. It stands alone at the end of the utterance.
2. It follows a pause of at least `end_command_pause_ms` (200 ms).
3. No speech follows it for `end_command_hold_ms` (1200 ms).

A phrase may also be said with "it" or "this" at its end: "ask me before sending it"
counts as "ask me before sending". Only a trailing "it" or "this" is allowed; any other
extra word makes the words dictated text.

So "let's go ahead with option B" does not end the dictation.

**Precedence.** Several phrases start with the same words: "go ahead" is an end command
and the start of "go ahead right away". Nothing is decided until the hold has passed, so
"go ahead" followed within the hold by "right away" is never taken as the plain end command.
The longest phrase that matches the closing words wins: "go ahead right away" and "go
ahead without confirmation" (go ahead now) over "go ahead" (end) over "go" (end). The
confirm-first phrases begin with "ask" or "confirm", which no other phrase begins with, so
they need no precedence. The phrase lists are checked on load: no
phrase may appear in two lists. A phrase that starts another one is allowed, because the
longest match settles it.

The pause and the hold come from VUC-R6 (an Apple M1 Pro laptop, synthetic speech, 2026-11-24); R5
re-checks on the operator's speech. VUC-R6 counted false ends on dictations whose text
contains these words ("go", "go ahead", "right away", "without confirmation", "ask for
confirmation", "before sending"), and missed ends: 200 / 1200 ms had none of either in 70
dictations, where 400 / 800 ms had 2 false ends and 8 missed.

**Timing rules.**

- Pauses and holds are measured on the speech/silence detector's decisions, net of its own
  confirmation delay, so a configured hold is the silence the user actually leaves.
- The start of a dictation counts as a pause: a dictation that is only "done" ends, with no
  text.
- Once a hold passes with no closing phrase, the words before it are dictated text; a later
  phrase is looked for only after that silence.
- The wait after a closing phrase includes the transcription of the audio so far; the
  measurement reports it as part of the extra wait.

The read-back shows the text without its closing phrase. If a phrase was taken as text,
or text as a phrase, the user corrects it in the read-back, or by keyboard.

**To be measured (VUC-R1), not in effect:** speech that resumes after an early read-back
withdraws that read-back and keeps appending to the input. If a withdrawn read-back proves
cheap enough, a dictation may also end on a silence.

_Approved 2026-11-24 by ZK. The pause and hold values and the timing rules
approved 2026-11-24 by ZK (VUC-R6)._

## Going Ahead or Waiting for OK

After correction, a dictation either **waits for the user's OK** on its read-back
(§ Answering a Read-Back) or **goes ahead at once**, by `auto_submit`: `false`, the
default, waits for OK; `true` goes ahead.

With `true`, the read-back is still shown or spoken afterwards, as the record of what went
ahead. It can be undone where the destination allows: a queued session input before the
agent reads it; a task draft.

`auto_submit` is set globally and may be set per surface (for example `[voice.memo]`). A
project or spec draft is never approved by going ahead; it only reaches its draft.

The **go ahead now** and **confirm first** closing phrases override `auto_submit` for one
dictation (§ Closing phrases). Whether they may is set by `override_phrases` (default
`true`). When it is `false`, they act as plain end commands: the dictation ends, and only
`auto_submit` decides what follows.

_Approved 2026-11-24 by ZK._

### Ambient input waits for the enrolled user

Input heard by an always-on microphone, through a wake or a trigger, is **ambient**
([Voice Apps → Ambient and explicit input](Voice-Apps.md#ambient-and-explicit-input)). A call on
a speaker, a video, a television or a visitor can say the wake phrase, a request and a closing
phrase as easily as the user. The presence that lets the desktop's wake reach the fleet
([Voice Apps → The desktop's always-on Manager wake](Voice-Apps.md#the-desktops-always-on-manager-wake))
says that someone is at the device, never who spoke. So, for ambient input:

- **`auto_submit` is off.** An ambient dictation waits for a confirmation on its read-back,
  whatever `auto_submit` says globally or for the surface.
- **A go-ahead-now phrase is a plain end command,** whatever `override_phrases` says: the dictation
  ends and its read-back waits. A confirm-first phrase waits, as it always does.
- **Only the enrolled user's confirmation commits it** to the user's fleet: a waiting session's
  input, a task or a draft, or the Manager
  ([Voice Dictation Intents → What OK Commits](Voice-Dictation-Intents.md#what-ok-commits)). The
  confirmation is:
  - **by default, a confirm on the device that heard the wake,** given after the read-back is
    presented: a key, a click or a tap on the read-back, the keyboard path every read-back has.
    Only a person's own input counts. An input event that the platform marks as injected or
    synthesized, or that a process of the session or of the fleet produced (an agent driving the
    desktop, a remote-control or automation tool), is not a confirm, and the read-back stays
    pending. Where the platform cannot tell a person's input from injected input, the read-back is
    confirmed on a trusted device instead, as a proposal card
    ([Voice Apps → Authority levels and escalation](Voice-Apps.md#authority-levels-and-escalation));
  - **with the user's opt-in only, a spoken OK that passes the user's speaker verification**
    (`ambient_confirm = "device_or_voice"`, which the user sets on a trusted device): the answer's
    own audio passes the verification a Manager wake passes
    ([Voice Activation → Wake detection stages](Voice-Activation.md#wake-detection-stages), stage
    4), against the user's own enrolled profile and its calibrated threshold
    ([Voice Activation → Voice enrollment](Voice-Activation.md#voice-enrollment)). Where the user
    turns it on, the setting says that a recording of the user's voice passes that verification,
    so the user's own "OK" in a video or a call can commit what the same audio asked for. An OK
    that fails it, or any spoken OK while the user has no enrolled profile, does not commit: the
    read-back stays pending, says that the OK was not recognised as the user's, and the device
    confirm still works. Without the opt-in, no spoken answer commits ambient input, and the
    read-back says that a confirm on the device is needed.
- **A spoken OK answers only the latest presentation, and only for a short time.** It counts only
  when it starts after the read-back's latest presentation (shown, and spoken where it is spoken)
  and within `ambient_ok_window_secs` (30 s) of it. An OK that started earlier answers nothing, and
  one that comes later says that it came too late and leaves the read-back pending.
- **A correction restarts the read-back.** A correction from any voice changes the text, and the
  changed text is presented again, its `understood` sentence naming the change. Only a
  confirmation given after that presentation commits it, so an OK that answered the old text never
  commits the new one.
- **An answer a model reads as OK is a spoken OK.** When an unmatched answer goes to the model
  ([Answering a Read-Back](#answering-a-read-back)) and the model reads it as OK, it commits
  ambient input only as a spoken OK does: with the opt-in, in the user's verified voice, within the
  window of the latest presentation. Otherwise the read-back stays pending.
- **A pending ambient read-back expires.** If nothing confirms it within `ambient_pending_secs`
  (120 s) of its latest presentation, it is cancelled: nothing is committed, the record says that
  it expired, and the device says so once. A request heard from a recording therefore cannot wait
  for the user's next "yes" in another conversation.
- **A cancel from any voice cancels,** because refusing is always safe.
- **The record says how it was confirmed:** `input_mode`, `confirmed_by`, `speaker_score` and
  `expired_at` in [The ReadBack Record](#the-readback-record).

Speaker verification is a signal, not authentication: it turns away the other voices in the room,
not a recording or a close imitation of the user, which
[Voice Activation → Voice enrollment](Voice-Activation.md#voice-enrollment) does not expect it to
reject. So the device confirm, the one only a person at the device can give, is the default, and a
spoken OK is the user's own opt-in, made knowing that risk. Inside a voice app's own session,
which reaches the fleet only through a proposal the user taps, the read-back is answered under the
app's authority and its speaker gate
([Voice Apps → Authority levels and escalation](Voice-Apps.md#authority-levels-and-escalation));
its input is ambient too, so `auto_submit` and the go-ahead-now phrases are off there as well.
Explicit input is unchanged.

_Proposed 2026-12-10 for the security finding #138 (the auto-submit and go-ahead-now phrases let an
ambient desk wake commit without waiting for OK); not approved._ The finding's record,
[#138](../issues/2026-12-10-auto-submit-and-go-ahead-now-phrases-let-an-ambient-desk-wake-commit-without-waiting-for-ok.org),
names the code that commits ambient input today: the always-on listener creates a task from any
utterance that starts with the leader phrase, with no read-back. The questions left to the owner
(the window's and the expiry's values, voice-app sessions) are listed in
[Voice Apps → Open decisions for the owner](Voice-Apps.md#open-decisions-for-the-owner).

## Answering a Read-Back

While a read-back is pending, an utterance is parsed as an answer, not as new content:

- OK, or a configured synonym ("yes", "correct", "go ahead"): commit.
- A replacement: "not X, Y"; "change X to Y"; "it's Y" for the last marked word.
- A spelling: "spell it: B M two five".
- An item operation (feedback): "drop the second one", "the last one is about line 140".
- "Scratch that", then new text.
- Cancel.

When an answer changes the text, a mark outside the changed words stays on its word, and a mark
inside them is dropped: those words are now the user's. After a model's correction, a mark stays
only if its word is still in the text exactly once.

A replacement whose new words are the words it replaces changes nothing: it is asked about once,
as an answer that does not apply, never taken as a change. When an answer does change the text,
the next read-back's `understood` sentence names the change ("LedgerReader instead of
LedgerWriter"), so a misheard replacement is heard, not only shown, before the OK. _Proposed._

An answer no pattern matches goes to a model, which reads it as OK, cancel or a correction.
Approval with any change ("yes, but with 256") is a correction, never OK. When the model is
unsure or fails, or its correction does not apply to the text, the answer is asked about once.
Doubt never commits. If the answer to that question is again unmatched or unclear, the read-back
stays pending and unchanged. The system says it did not understand and names the choices: OK, a
correction, cancel, or the keyboard. It never commits or cancels on its own.

OK commits only when the whole utterance is confirm words (`confirm_words`) and polite fillers
("please", "thanks", "thank you"); an utterance that adds anything else ("OK, and add a test") is
never a commit, and "OK, but drop the second one" is the item operation. "It's" followed by a
confirm word or by "fine", "right" or "good" ("it's fine") is ambiguous, approval or a replacement
by that word, and is asked about. A word that is not in `confirm_words`, such as "yeah", is not a
confirmation: the answer goes to the model. _(The VUC-R3 parser's choices; approved 2026-11-23 by ZK.)_ The answer's ASR prompt is the read-back text plus the original prompt. The keyboard can
edit the read-back at any time; voice is never the only way.

_Approved 2026-11-26 by ZK (S-1, G5, G6, G7)._

On ambient input, an OK commits only as
[Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user) says: by
default only a confirm on the device; a spoken OK, an answer the model reads as OK included, only
with the user's opt-in, in the user's verified voice and within 30 s of the latest presentation.
_Proposed (#138)._

## Committing

On OK, exactly the read-back text goes to the destination that
[Voice Dictation Intents](Voice-Dictation-Intents.md) named: a waiting session's input, a task
(launched or saved as a draft, per the surface), a project or spec draft (never approved by the
OK), or a call's decision ([Voice Channel](Voice-Channel.md)). The transcript, the corrections and
any anchors are recorded with it under the artifact-retention policy. With `auto_submit` false,
nothing is committed without OK, unless the user closed the dictation with a go-ahead-now phrase
([Closing phrases](#closing-phrases)). Ambient input is committed only on the enrolled user's
confirmation, whatever `auto_submit` or a closing phrase says
([Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user)).
_Proposed (#138)._

## The ReadBack Record

```typescript
interface ReadBack {
  id: string;
  corrected: string; // the read-back text as it stands: Stage 2's CorrectionResult.corrected, then each answer's changes
  corrections: Correction[]; // the marks still standing; each corrected_span is in `corrected`
  understood: string; // the action, in one sentence; the spoken part
  anchors?: Anchor[]; // feedback only; Voice-Dictation-Intents.md, Anchoring Feedback
  destination:
    | 'session_input'
    | 'task'
    | 'task_draft'
    | 'project_draft'
    | 'spec_draft'
    | 'manager' // manager: a question to the Manager Agent
    | 'call_decision';
  input_mode: 'explicit' | 'ambient'; // Voice-Apps.md, Ambient and explicit input
  confirmed_by?: 'device' | 'voice' | 'went_ahead'; // set on commit; went_ahead: auto_submit or a go-ahead-now phrase
  speaker_score?: number; // a spoken OK on ambient input: its speaker-verification score
  expired_at?: string; // an ambient read-back cancelled unconfirmed by ambient_pending_secs; nothing was committed
}
```

The whole `CorrectionResult` is recorded with the commit (§ Committing).

`Anchor` is specified in
[Voice Dictation Intents → Anchoring Feedback](Voice-Dictation-Intents.md#anchoring-feedback).

_Approved 2026-11-26 by ZK (S-1, G3, G4)._

`input_mode`, `confirmed_by`, `speaker_score` and `expired_at` are Proposed (#138): a committed
read-back whose `input_mode` is `ambient` never has `confirmed_by = 'went_ahead'`, one confirmed by
`voice` carries the score that passed, and an expired one committed nothing
([Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user)).

## Measurements

What is measured so far, in the voice prototypes:

- Turn end: 0.62 s.
- STT: 0.26 s.
- End of input (VUC-R2): 1500 ms for short inputs; a dictation ends on an explicit end or a
  closing phrase (pause 200 ms, hold 1200 ms; VUC-R6, synthetic speech).

The share confirmed with no correction and the rounds to OK are unmeasured. The metrics, all run on
the [Voice Backend System](Voice-Backend-System.md) benchmark harness:

- read-back latency: from the true end of speech to the read-back shown, and to its first audible
  sample: the first 20 ms of its audio with an RMS above 300, as in VUC-R2. With voice-tts this
  is its first audio sample (VUC-R1), with a per-stage breakdown. It counts from the true end of
  speech, what the user experiences, so it includes the wait for the end of input, whatever the
  context's end rule is (a key release, a closing phrase, a turn end or a silence); that wait is
  also reported on its own (VUC-R2, VUC-R6). VUC-R1 (an Apple M1 Pro laptop, synthetic
  speech, 2026-11-26): shown 1.29 s median (p90 1.47 s) and first audio 1.48 s (p90 1.72 s)
  from the true end of speech, a 0.6 s turn end included. _Approved 2026-11-26 by ZK (R1-1)._ _Approved 2026-11-26 by ZK (S-1, G2)._
- the share of read-backs confirmed with no correction;
- the rounds to OK.

The bars a build must meet before it ships, as starting points that evidence may revise:

- **Read-back latency:** the read-back shown p50 ≤ 1.5 s and p90 ≤ 2.5 s, and its first audible
  sample p50 ≤ 2.5 s and p90 ≤ 4.0 s, after the true end of speech. The turn-end wait and the rest
  of the per-stage breakdown are reported, with no bar per stage. _Approved 2026-12-07 by ZK
  (read-back latency from end of speech)._
- **The model fallback for answers** ([Answering a Read-Back](#answering-a-read-back)), on answers
  no pattern matches: at least 80 % interpreted right (a correction, a confirmation or a cancel), at
  most 15 % asked about, no wrong commit (an answer that is not OK taken as OK), and latency p90 ≤
  1.5 s. _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

## Configuration

```toml
[voice.readback]
spoken = "auto"                # "auto" (spoken when no screen) | "always" | "never"
confirm_words = ["ok", "yes", "correct", "go ahead"]   # answers to a pending read-back
low_confidence_asks = true
end_silence_ms = 1500          # calls and short inputs only (VUC-R2); no silence ends a dictation
end_commands = ["go", "go ahead", "done", "that's it"]
immediate_phrases = ["go ahead right away", "go ahead without confirmation", "go ahead without confirming", "do it right away", "no need to confirm"]
review_phrases = ["ask for confirmation before sending", "ask for confirmation before executing", "ask for confirmation first", "ask me before sending", "confirm with me first"]
end_command_pause_ms = 200     # VUC-R6 (an Apple M1 Pro laptop, synthetic speech, 2026-11-24); R5 re-checks
end_command_hold_ms = 1200     # VUC-R6 (an Apple M1 Pro laptop, synthetic speech, 2026-11-24); R5 re-checks
auto_submit = false            # dictation: false waits for OK on the read-back, true goes ahead at once; never for ambient input (Proposed, #138)
override_phrases = true        # whether "go ahead right away" / "ask for confirmation before sending" may override auto_submit; never for ambient input (Proposed, #138)
ambient_confirm = "device"     # what commits ambient input: "device", the default, or "device_or_voice", the user's opt-in, which a recording of the user's voice passes (Proposed, #138)
ambient_ok_window_secs = 30    # a spoken OK on ambient input counts only this long after the latest presentation (Proposed, #138)
ambient_pending_secs = 120     # an unconfirmed ambient read-back is cancelled this long after its latest presentation (Proposed, #138)
```

## Acceptance Gates

- No voice input is committed to a session, task or draft without the user's OK on its read-back,
  unless `auto_submit` is set for that surface, or the user closed the dictation with a
  go-ahead-now phrase ([Closing phrases](#closing-phrases)).

The gates for ambient input, Proposed (#138) with
[Ambient input waits for the enrolled user](#ambient-input-waits-for-the-enrolled-user):

- **Ambient input never goes ahead at once.** With `auto_submit = true` globally and for the
  surface, and `override_phrases = true`, an ambient dictation closed with each `immediate_phrases`
  entry, and one closed with an end command, leaves its read-back pending: nothing reaches the
  session, the task, the draft or the Manager before a confirmation. The control: the same
  fixtures given as explicit input go ahead, as `auto_submit` and the phrases say.
- **The device confirm is the default.** With `ambient_confirm` unset, a device confirm commits a
  pending ambient read-back, and a spoken OK in the user's own verified voice leaves it pending and
  says that a confirm on the device is needed. The control: with
  `ambient_confirm = "device_or_voice"`, the same OK commits.
- **Only the enrolled user confirms ambient input.** With `ambient_confirm = "device_or_voice"`, a
  spoken OK in another voice (another enrolled member of the household, an unenrolled voice,
  speech from a television), one whose score is below the user's calibrated threshold, and any
  spoken OK while the user has no enrolled profile each leave the read-back pending and say why.
  A cancel from any voice cancels.
- **A stale OK does not commit.** With the opt-in, on a fixture clock, an OK in the user's verified
  voice 31 s after the latest presentation leaves the read-back pending and says that it came too
  late. The control: the same OK 10 s after the presentation commits.
- **An OK answers only the latest read-back.** A correction arrives, and an OK in the user's
  verified voice starts before the corrected read-back is presented: nothing is committed. The
  corrected text is presented, and only an OK that starts after that presentation commits it, with
  the corrected text. The same holds for a device confirm given before the new presentation.
- **A model-read OK passes the same gate.** An unmatched answer that the model reads as OK commits
  nothing when it is spoken in another voice, or under the default `ambient_confirm = "device"`;
  with the opt-in, in the user's verified voice and within the window, it commits.
- **Synthetic input is not a device confirm.** A confirm that a process injects (a synthesized key
  press or click from a process of the session, through the platform's input-injection interface)
  leaves the read-back pending. The control: the same confirm from the keyboard or the pointer
  commits.
- **A pending ambient read-back expires.** On a fixture clock, an ambient read-back that nothing
  confirms is cancelled 120 s after its latest presentation. A device confirm after that commits
  nothing, and the record carries `expired_at`.
- **The record shows how ambient input was confirmed.** Every committed read-back carries
  `input_mode` and `confirmed_by`, and a spoken OK on ambient input carries `speaker_score`; no
  committed read-back with `input_mode = 'ambient'` has `confirmed_by = 'went_ahead'`.

## Cross-References

- [Voice Activation](Voice-Activation.md) — the activation modes, whose ends end the input; the
  speaker verification a spoken OK on ambient input passes.
- [Voice Apps](Voice-Apps.md) — ambient and explicit input, the authority levels and the speaker
  gate.
- [Voice Transcription](Voice-Transcription.md) — the correction records the read-back marks.
- [Voice Dictation Intents](Voice-Dictation-Intents.md) — the destinations OK commits to.
- [Voice Channel](Voice-Channel.md) — calls, whose decisions are read back.
- [Voice Backend System](Voice-Backend-System.md) — TTS and its content adaptation.
- [Eye Tracking](Eye-Tracking.md) — gaze anchors shown in the read-back.
