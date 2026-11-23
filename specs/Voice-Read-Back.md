---
title: Voice Read-Back and Confirmation
status: Draft
last_updated: 2026-11-23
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

_Approved 2026-11-21 by Zahary Karadjov._

## Goals

- Nothing from voice input is committed without the user's OK on its read-back, unless
  `auto_submit` is set for that surface.
- A keyboard path to edit and confirm the read-back, always: voice is never the only way.
- Read-back latency measured, from the end of speech to the read-back shown and to it audible.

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
screen is present the read-back is shown and the action may also be spoken; where none is (a voice
memo, a channel message), the action and the text are spoken or sent as a message. Spoken parts
use the TTS content adaptation ([Voice Backend System](Voice-Backend-System.md)): identifiers are
spelled or pronounced from the vocabulary, code is never read aloud.

## When the Read-Back Comes

After the end of the user's input, not after every pause: the surface's explicit end (key release,
a button, a spoken "done"), or the silence below. In the prototypes the call's 0.6 s turn end cut 13 of 44 mid-sentence pauses, and in
dictation each cut would be an early read-back.

The end of input is the activation mode's end
([Voice Activation → Activation Modes](Voice-Activation.md#activation-modes)) or a silence of
`end_silence_ms`, whichever comes first.

## Answering a Read-Back

While a read-back is pending, an utterance is parsed as an answer, not as new content:

- OK, or a configured synonym ("yes", "correct", "send it"): commit.
- A replacement: "not X, Y"; "change X to Y"; "it's Y" for the last marked word.
- A spelling: "spell it: B M two five".
- An item operation (feedback): "drop the second one", "the last one is about line 140".
- "Scratch that", then new text.
- Cancel.

An answer no pattern matches is interpreted by a model as a correction, or, if it cannot be, asked
about once.

OK commits only when the whole utterance is confirm words (`confirm_words`) and polite fillers
("please", "thanks", "thank you"); an utterance that adds anything else ("OK, and add a test") is
never a commit, and "OK, but drop the second one" is the item operation. "It's" followed by a
confirm word or by "fine", "right" or "good" ("it's fine") is ambiguous, approval or a replacement
by that word, and is asked about. A word that is not in `confirm_words`, such as "yeah", is not a
confirmation: the answer goes to the model. _(The VUC-R3 parser's choices; approved 2026-11-23 by Zahary Karadjov.)_ The answer's ASR prompt is the read-back text plus the original prompt. The keyboard can
edit the read-back at any time; voice is never the only way.

## Committing

On OK, exactly the read-back text goes to the destination that
[Voice Dictation Intents](Voice-Dictation-Intents.md) named: a waiting session's input, a task
(launched or saved as a draft, per the surface), a project or spec draft (never approved by the
OK), or a call's decision ([Voice Channel](Voice-Channel.md)). The transcript, the corrections and
any anchors are recorded with it under the artifact-retention policy. With `auto_submit` false,
nothing is committed without OK.

## The ReadBack Record

```typescript
interface ReadBack {
  id: string;
  corrected: CorrectionResult; // Voice-Transcription.md, Stage 2
  understood: string; // the action, in one sentence; the spoken part
  anchors?: Anchor[]; // feedback only; Voice-Dictation-Intents.md, Anchoring Feedback
  destination:
    | 'session_input'
    | 'task'
    | 'task_draft'
    | 'project_draft'
    | 'spec_draft'
    | 'call_decision';
}
```

`Anchor` is specified in
[Voice Dictation Intents → Anchoring Feedback](Voice-Dictation-Intents.md#anchoring-feedback).

## Measurements

What is measured so far, in the voice prototypes:

- Turn end: 0.62 s.
- STT: 0.26 s.

Correction, the read-back shown and the read-back spoken are unmeasured. The metrics, all run on
the [Voice Backend System](Voice-Backend-System.md) benchmark harness:

- read-back latency: from the true end of speech to the read-back shown, and to it audible, with a
  per-stage breakdown;
- the share of read-backs confirmed with no correction;
- the rounds to OK.

## Configuration

```toml
[voice.readback]
spoken = "auto"                # "auto" (spoken when no screen) | "always" | "never"
confirm_words = ["ok", "yes", "correct", "send it"]
low_confidence_asks = true
end_silence_ms = 2000          # an initial guess; to be measured
```

## Acceptance Gates

- No voice input is committed to a session, task or draft without the user's OK on its read-back,
  unless `auto_submit` is set for that surface.

## Cross-References

- [Voice Activation](Voice-Activation.md) — the activation modes, whose ends end the input.
- [Voice Transcription](Voice-Transcription.md) — the correction records the read-back marks.
- [Voice Dictation Intents](Voice-Dictation-Intents.md) — the destinations OK commits to.
- [Voice Channel](Voice-Channel.md) — calls, whose decisions are read back.
- [Voice Backend System](Voice-Backend-System.md) — TTS and its content adaptation.
- [Eye Tracking](Eye-Tracking.md) — gaze anchors shown in the read-back.
