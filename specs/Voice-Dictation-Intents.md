---
title: Voice Dictation Intents
status: Draft
last_updated: 2026-11-24
---

# Voice Dictation Intents

<!-- cspell:words ASR readbacks -->

> **Status:** ☐ Planned.

## Summary

What a voice utterance outside a call is for, and where it goes once the user says OK: feedback
to a session waiting for input, anchored to what the user was looking at; a new task; a project
or spec draft; or a question to the Manager. A surface that fixes the intent skips parsing; an
utterance from a memo, a channel message or an always-on wake is parsed. A long dictation may be
structured by an agent before it is read back.

_Approved 2026-11-21 by Zahary Karadjov. Intent Parsing moved here from
[Voice Channel](Voice-Channel.md) and the Spoken Task Specification Flow from
[Voice Backend System](Voice-Backend-System.md) (its former Manager Audio Call Flow)._

## Goals

- One intent model for every voice surface.
- What OK commits is stated per intent, before the user says it.
- An OK never approves a spec or a project: those are always drafts.

## Non-Goals

- Calls: see [Voice Channel](Voice-Channel.md).
- How the read-back is shown, spoken and answered: see [Voice Read-Back](Voice-Read-Back.md).

## Intents

| Intent          | Destination                 | Surfaces that fix it                                                                                                                                | The read-back's "understood" sentence                                                        | What OK commits                                                                                                       |
| --------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `feedback`      | the waiting session's input | the task-details composer and review sidebar while a session waits or runs; an editor's reply input; an always-on wake on a focused waiting session | "N feedback items for <session>, anchored to …"                                              | one message to the session, anchored items in RS-AREQ11's form ([Anchoring Feedback](#anchoring-feedback))            |
| `task`          | a task                      | the WebUI composer before Go; `ah task --voice-input`; the launcher's hold-to-talk                                                                  | "Launch a task in <repository> on <branch> with <agent>: <title>", or "Save a task draft: …" | the task launched where the read-back says "launch", otherwise saved as a draft ([What OK Commits](#what-ok-commits)) |
| `project_draft` | a project draft             | — (parsed)                                                                                                                                          | "Create a project draft: <title>"                                                            | a draft only                                                                                                          |
| `spec_draft`    | a spec draft                | — (parsed)                                                                                                                                          | "Create a spec draft: <title>"                                                               | a draft only, never marked approved ([Spec-Writing.md](Spec-Writing.md))                                              |
| `question`      | the Manager Agent           | — (parsed)                                                                                                                                          | "Ask the Manager: …"                                                                         | a request to the Manager                                                                                              |
| `memo`          | channel routing             | a voice memo, a channel voice message                                                                                                               | "Route this memo: …"                                                                         | routed as [Communication Channels](Communication-Channels.md#voice-channel) specifies                                 |

<a id="stage-3-intent-parsing"></a>

## Intent Parsing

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

Where the surface fixes the intent it is not parsed: a waiting session's composer is `feedback`, a
call's utterance is conversation. Parsing runs for dictation, memos, channel messages and
always-on wakes.

## Anchoring Feedback

Each feedback item is anchored to what the user was looking at when it was said: a file and line
range in a diff, a hunk, a spec section or a paragraph of a report. The anchor's source is, in
order of preference: gaze ([Eye Tracking](Eye-Tracking.md)), the selection, the cursor, the
viewport. The read-back shows each anchor and its source. An anchored item is sent as
`Regarding "<anchor>": <text>`, the form the review sidebar's Comment uses
([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md), RS-AREQ11).

```typescript
interface Anchor {
  item: number;
  span: [number, number]; // the item's text in the read-back's corrected text, [start, end)
  ref: string; // file:line-range, hunk id, spec section or resource URI
  source: 'gaze' | 'selection' | 'cursor' | 'viewport';
  gaze_quality?: number; // [0, 1], from the gaze record (Eye-Tracking.md)
}
```

## Structuring

Only a project, a spec or a long dictation is structured before its read-back. Then a
`DialogueBackend` — `local-manager`, `browser-chat` or `api-realtime`
([Voice Backend System](Voice-Backend-System.md)) — structures the text into a `TaskDraft`:
requirements, constraints, repository target, branch target, desired agents, model preferences,
and risk notes.

## Spoken Task Specification Flow

Dictating a task is a controller layered above the backend registry.

1. The user dictates (launcher hold-to-talk, the WebUI composer, `ah task --voice-input`, the
   always-on name, a voice memo, or a channel voice message).
2. ASR runs with the workspace identifiers as its prompt, then domain correction
   ([Voice Transcription](Voice-Transcription.md)).
3. When the dictation is a project, a spec or a long dictation, a `DialogueBackend` structures the
   text into a `TaskDraft` ([Structuring](#structuring)).
4. The read-back presents the corrected text and the draft ([Voice Read-Back](Voice-Read-Back.md)).
5. The user says OK, corrects, or cancels.
6. On OK, Agent Harbor launches the normal task path where the read-back said "launch", and
   otherwise saves the draft; a project or spec is always saved as a draft.

The launch operation must stay inside Agent Harbor. Web providers may help draft,
clarify, research, or summarize, but they should not directly execute local shell
commands or launch agents without Agent Harbor's confirmation gate.

## What OK Commits

| Intent                        | Commit                                                                                                                                                                       | Returned id                  |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `feedback`                    | one message to the waiting session's input                                                                                                                                   | the session message's id     |
| `task`                        | the task launched where the read-back says "launch", otherwise a saved task draft; in the WebUI composer OK fills the composer and its launch options, and Go still launches | the task's or the draft's id |
| `project_draft`, `spec_draft` | a draft file; never marked approved                                                                                                                                          | the draft's id               |
| `question`                    | a request to the Manager Agent                                                                                                                                               | the Manager message's id     |
| `memo`                        | routed per [Communication Channels](Communication-Channels.md#voice-channel)                                                                                                 | the routed message's id      |

A dictation reaches its destination on the user's OK, or at once when it goes ahead
([Voice Read-Back → Going Ahead or Waiting for OK](Voice-Read-Back.md#going-ahead-or-waiting-for-ok));
a project or spec draft is never approved by either. _Approved 2026-11-24 by Zahary Karadjov._

The id is what `POST /api/v1/voice/readbacks/{readBackId}/confirm` returns
([REST-Service/API.md](REST-Service/API.md) § Voice Input, TTS, and Calls).

## Measurements

- Intent accuracy per surface, on a fixture of feedback, task, project, spec and question
  utterances.
- `TaskDraft` field accuracy against a key, and the structuring latency.
- Anchoring accuracy, per anchor source, with and without gaze.

## Cross-References

- [Voice Read-Back](Voice-Read-Back.md) — what the user confirms before a commit.
- [Voice Transcription](Voice-Transcription.md) — the corrected text the intent is parsed from.
- [Voice Activation](Voice-Activation.md) — where an always-on wake goes.
- [Eye Tracking](Eye-Tracking.md) — gaze anchors.
- [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md) — RS-AREQ11's comment form.
- [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) — the composer.
- [CLI/task.md](CLI/task.md) — `ah task --voice-input`.
- [Communication Channels](Communication-Channels.md) — memos and channel voice messages.
- [Spec-Writing.md](Spec-Writing.md) — draft status.
