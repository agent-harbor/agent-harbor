---
title: Voice Read-Back and Confirmation
status: Draft
last_updated: 2026-11-24
---

# Voice Read-Back and Confirmation

<!-- cspell:words ASR TTS -->

> **Status:** ☐ Planned.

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
  phrase ([Closing phrases](#closing-phrases)). Neither exception applies to ambient input
  ([Ambient input](#ambient-input)).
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

A verdict whose decision the user delegated
([Voice-Channel.md → The Prepared Call](Voice-Channel.md#the-prepared-call)) is read back once,
as "Recorded: …", with no "Confirm, change, or discard?"; "undo" within 10 s reverses it.
_Approved 2026-12-16 by ZK (call-demo q21)._

**When a call's verdict is read back.** An inbox call's verdicts are read back after each item
or after the mode ends (`verdict_review`,
[Voice-Channel.md → The Inbox Voice Mode](Voice-Channel.md#the-inbox-voice-mode)). Any other
call's verdict is read back before the call closes. On an end phrase, or when the caller marks the
situation decided, Agent Harbor says it is noting the decision, writes the verdict, reads it back
and waits for the answer; the call closes after the answer and its 10 s undo. Hang up, or the
call's idle or maximum-duration limit, ends the call at once: its verdict is written after the
call and left to confirm, as after "later".
_Approved 2026-12-18 by ZK (q25)._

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

| The user says (defaults)                                                                                                                                                          | Kind          | What happens                                                                          |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------- | ------------------------------------------------------------------------------------- |
| "go", "go ahead", "done", "that's it" (`end_commands`)                                                                                                                            | end           | the dictation ends; `auto_submit` decides what follows                                |
| "go ahead right away", "go ahead without confirmation", "go ahead without confirming", "do it right away", "no need to confirm" (`immediate_phrases`)                             | go ahead now  | the dictation ends and goes ahead without waiting for OK, whatever `auto_submit` says |
| "ask for confirmation before sending", "ask for confirmation before executing", "ask for confirmation first", "ask me before sending", "confirm with me first" (`review_phrases`) | confirm first | the dictation ends and its read-back waits for OK, whatever `auto_submit` says        |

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

### Ambient input

Input heard by an always-on microphone is ambient
([Voice Apps → Ambient and explicit input](Voice-Apps.md#ambient-and-explicit-input)): anyone in
the room, a recording or a television can produce it, closing phrases included. Its read-back
always waits for OK. `auto_submit` and the go-ahead-now closing phrases do not apply to it, and
"go ahead right away" in an ambient utterance is dictated text.

The ambient commit gate of `ah-voice` (`ah_voice::ambient_commit`) accepts an OK only on the device
that heard the request, bound to the read-back, once and in time, and only when the gate's own
confirm surface attests the confirming input as a person's (`InputOrigin::Person`). Its threat model
is the one this section follows:

- **Untrusted:** every audio source; sandboxed processes, among them the agents the listener
  starts; remote input; and Agent Harbor's own desktop automation (`ah desktop` in `current_user`
  mode, [Computer Use → Execution Modes](Computer-Use/Computer-Use.md#execution-modes)), which acts
  for a sandboxed agent on the person's own desktop. An agent on the same desktop is an adversary:
  its click must never count as the person's.
- **Trusted:** unsandboxed processes of the user that act for the user.

On the desktop (`crates/ah-background`, `voice_confirm`):

- **One module reaches the gate.** The listener never holds the gate, its confirm control, its
  confirm surface or a proof; a source-level test pins every name and call of them to that module.
- **What each surface reports.** The surface reports what the platform tells it, never more:

  | Surface                                      | Reported as                           | Confirms            |
  | -------------------------------------------- | ------------------------------------- | ------------------- |
  | Launcher confirm view, native Wayland client | `WaylandUnreported`                   | yes                 |
  | Launcher confirm view under X11 or Xwayland  | `Unreported` (source not read)        | no                  |
  | Launcher confirm view on macOS or Windows    | `Unreported` (source not read)        | no                  |
  | Notification of an allowlisted server¹       | relayed activation, sender in `/proc` | yes, if unsandboxed |
  | Any notification on an X11 session           | relayed activation on X11             | no                  |

  ¹ The notification allowlist ships **empty**, so today no notification server gets the read-back
  and every on-device confirm is the launcher's confirm view as a native Wayland client, or is
  refused.

  The view's toolkit reports neither an X11 event's source device nor its `send_event` flag, nor a
  macOS event's posting process, nor Windows' injected flags, so XTEST, `XSendEvent`, a posted
  `CGEvent` and `SendInput` cannot be told from a person there. Until a reader of those fields
  exists, the view is not offered on those desktops and an always-on request is refused with "use
  hold-to-talk or the launcher". An accessibility action is no input event: the view's buttons have
  no default accessibility action.

- **Automation suspends every attestation.** While any `ah desktop` session is registered (a live
  entry in the automation session registry), or while that cannot be determined, no input and no
  relayed activation is attested at all. A session's metadata never exempts it, not even when it
  says the session drives an isolated session of its own: that metadata lives in a shared temporary
  directory that a sandboxed agent may be able to write. Any future trust in an automation session
  must come from the daemon's own record of that session, never from a file in a shared or
  agent-writable location. The confirm view checks at both ends of a click: a press that began
  while automation ran does not confirm, even when released after it ended.
- **A click that does not confirm spends nothing.** Injected, unreported or unverified input, and
  any input while automation runs, leave the read-back pending and on screen, with a note saying why
  (for automation: that it is running and that the request is still waiting). Only a person's
  attested click, Cancel, a dismissal, the deadline or a stop ends it.
- **Arming.** The confirm view's "Run task" takes only a pointer press that begins at least 1 s
  after the view appeared and after its last change (a new read-back, a note, a layout change, the
  button or window moving, the window resizing or gaining or losing focus, the launcher being shown
  again after it was hidden, or starting to hide); any such change re-arms it. Its buttons take no
  keyboard focus, and while it shows the composer neither changes nor sends.
- **The notification.** Only a server on the allowlist, by `GetServerInformation` and by its
  process's executable, gets the notification read-back. The allowlist ships empty: its one
  candidate, GNOME Shell, stays off it until the nixosTest `ah-voice-read-back-desktop-test` has
  run under the VM isolation unit and shown GNOME Shell's action path to be sound; that run gates
  any non-empty allowlist. For an allowlisted server, the actions carry a per-read-back nonce, are
  taken only from the server's unique bus name for the notification's own id, and have no `default`
  action; a "Run task" sooner than 1 s after the notification was shown is ignored; a "Run task" is
  attested from the sender's process as `/proc` shows it. The notification is resident, so a "Run
  task" that does not confirm leaves it on screen.
- The text read back is exactly what is committed: a command with a character a read-back cannot
  show faithfully, or wider than 100 display columns, is refused, not cleaned or cut.

No spoken answer confirms ambient input here: the listener proposes every read-back with no operator
input, and the gate's default policy refuses a spoken OK.

_Proposed, 2026-12-10, revised 2026-12-12 (security fix); awaiting operator approval._

## Answering a Read-Back

While a read-back is pending, an utterance is parsed as an answer, not as new content:

- OK, or a configured synonym ("yes", "correct", "go ahead", "confirm"): commit.
  _Approved 2026-12-27 by the principles council ("confirm" as a confirm word)._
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

## Committing

On OK, exactly the read-back text goes to the destination that
[Voice Dictation Intents](Voice-Dictation-Intents.md) named: a waiting session's input, a task
(launched or saved as a draft, per the surface), a project or spec draft (never approved by the
OK), or a call's decision ([Voice Channel](Voice-Channel.md)). The transcript, the corrections and
any anchors are recorded with it under the artifact-retention policy. With `auto_submit` false,
nothing is committed without OK, unless the user closed the dictation with a go-ahead-now phrase
([Closing phrases](#closing-phrases)).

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
}
```

The whole `CorrectionResult` is recorded with the commit (§ Committing).

`Anchor` is specified in
[Voice Dictation Intents → Anchoring Feedback](Voice-Dictation-Intents.md#anchoring-feedback).

_Approved 2026-11-26 by ZK (S-1, G3, G4)._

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
confirm_words = ["ok", "yes", "correct", "go ahead", "confirm"]   # answers to a pending read-back
low_confidence_asks = true
end_silence_ms = 1500          # calls and short inputs only (VUC-R2); no silence ends a dictation
end_commands = ["go", "go ahead", "done", "that's it"]
immediate_phrases = ["go ahead right away", "go ahead without confirmation", "go ahead without confirming", "do it right away", "no need to confirm"]
review_phrases = ["ask for confirmation before sending", "ask for confirmation before executing", "ask for confirmation first", "ask me before sending", "confirm with me first"]
end_command_pause_ms = 200     # VUC-R6 (an Apple M1 Pro laptop, synthetic speech, 2026-11-24); R5 re-checks
end_command_hold_ms = 1200     # VUC-R6 (an Apple M1 Pro laptop, synthetic speech, 2026-11-24); R5 re-checks
auto_submit = false            # dictation: false waits for OK on the read-back, true goes ahead at once
override_phrases = true        # whether "go ahead right away" / "ask for confirmation before sending" may override auto_submit
```

"confirm" in `confirm_words`: a verdict read-back asks "Confirm, change, or discard?", so the
word it asks for is an answer.
_Approved 2026-12-27 by the principles council ("confirm" as a confirm word)._

## Acceptance Gates

- No voice input is committed to a session, task or draft without the user's OK on its read-back,
  unless `auto_submit` is set for that surface, or the user closed the dictation with a
  go-ahead-now phrase ([Closing phrases](#closing-phrases)).

## Cross-References

- [Voice Activation](Voice-Activation.md) — the activation modes, whose ends end the input.
- [Voice Transcription](Voice-Transcription.md) — the correction records the read-back marks.
- [Voice Dictation Intents](Voice-Dictation-Intents.md) — the destinations OK commits to.
- [Voice Channel](Voice-Channel.md) — calls, whose decisions are read back.
- [Voice Backend System](Voice-Backend-System.md) — TTS and its content adaptation.
- [Eye Tracking](Eye-Tracking.md) — gaze anchors shown in the read-back.
