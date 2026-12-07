---
title: Voice Dictation Intents
status: Draft
last_updated: 2026-11-27
---

# Voice Dictation Intents

<!-- cspell:words ASR readbacks -->

> **Status:** ☐ Planned.

## Summary

What a voice utterance outside a call is for, and where it goes once the user says OK: feedback
to a session waiting for input, anchored to what the user was looking at; a new task; a project
or spec draft; or a question to the Manager. A surface that fixes the intent skips parsing; an
utterance from a memo, a channel message or an always-on wake is parsed, and rough notes are parsed
together when they are distilled. A long dictation may be structured by an agent before it is read
back. _The rough-note clause: Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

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

A voice memo or a channel voice message fixes no intent. It is parsed into one of the rows above,
and its read-back goes back through the same channel
([Communication Channels](Communication-Channels.md#voice-channel)).

_Approved 2026-11-26 by Zahary Karadjov (S-1, G9; relayed by voice-mgr)._

A rough note fixes no intent and is not parsed at capture. Its intent is found when it is
distilled ([Distilling Notes](#distilling-notes)). _Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

<a id="stage-3-intent-parsing"></a>

## Intent Parsing

After correction, the transcript is parsed into a structured intent:

```typescript
type VoiceIntent =
  | { type: 'feedback'; task_id: string; response: string }
  | { type: 'task'; prompt: string; references: string[] }
  | { type: 'project_draft'; title: string; text: string }
  | { type: 'spec_draft'; title: string; text: string }
  | { type: 'question'; query: string }
  | { type: 'conversation'; text: string }; // a call's utterance; fixed, never parsed
```

Intent parsing can use a lightweight LLM call or rule-based patterns for common intents.

Where the surface fixes the intent it is not parsed: a waiting session's composer is `feedback`, a
call's utterance is conversation. Parsing runs for dictation, memos, channel messages and
always-on wakes.

A parsed utterance is `feedback` only when it names or plainly refers to a session waiting for
input. Otherwise it is parsed as another intent. The read-back names the session, so a wrong one
is corrected there.

_Approved 2026-11-26 by Zahary Karadjov (S-1, G8, G10; relayed by voice-mgr)._

## Anchoring Feedback

Each feedback item is anchored to what the user was looking at when it was said: a file and line
range in a diff, a hunk, a spec section or a paragraph of a report. The anchor is the best-scoring
object of the item's moment ([Eye Tracking → Consumers](Eye-Tracking.md#consumers)), from gaze,
the selection, the cursor and the viewport. The read-back shows each anchor and its source. An anchored item is sent as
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

_Approved 2026-11-26 by Zahary Karadjov (S-1, G14; relayed by voice-mgr)._

## Structuring

Only a project, a spec or a long dictation is structured before its read-back. Then a
`DialogueBackend` — `local-manager`, `browser-chat` or `api-realtime`
([Voice Backend System](Voice-Backend-System.md)) — structures the text into a `TaskDraft`:
requirements, constraints, repository target, branch target, desired agents, model preferences,
and risk notes.

```typescript
interface TaskDraft {
  requirements: string[]; // one item per thing asked for, in the user's words
  constraints: string[]; // each limit on how it is done (what must not happen, what it must stay compatible with, budgets, deadlines, fixed choices), in the user's words
  repository: string | null; // one of the workspace's
  branch: string | null; // as named; may be new
  agents: string[]; // workspace names
  models: string[]; // workspace names
  risk_notes: string[];
}
```

A field the user did not speak to is empty or null; it is never filled in. _(What `constraints`
holds: Proposed.)_

_Approved 2026-11-26 by Zahary Karadjov (S-1, G12; relayed by voice-mgr)._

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

A task parsed from a memo, a channel message or a wake is saved as a draft. Those surfaces carry
no launch options, so their read-back never says "launch". _Approved 2026-11-26 by Zahary Karadjov (S-1, G11; relayed by voice-mgr)._

A dictation reaches its destination on the user's OK, or at once when it goes ahead
([Voice Read-Back → Going Ahead or Waiting for OK](Voice-Read-Back.md#going-ahead-or-waiting-for-ok));
a project or spec draft is never approved by either. _Approved 2026-11-24 by Zahary Karadjov._

The id is what `POST /api/v1/voice/readbacks/{readBackId}/confirm` returns
([REST-Service/API.md](REST-Service/API.md) § Voice Input, TTS, and Calls).

## Distilling Notes

<a id="distilling-notes"></a>

Distilling turns the user's unreviewed rough notes
([Communication-Channels.md](Communication-Channels.md#rough-notes)) into proposals:

1. Each note is parsed into a `VoiceIntent` ([Intent Parsing](#intent-parsing)), or "no action".
2. One Manager pass reads them together: it merges duplicates, joins notes that continue one
   another, and attaches a note that names a session to it as `feedback`.
3. Each proposal is one `VoiceIntent` with the ids of the notes it came from.

A proposal is answered like a read-back: accept, edit or drop. Accepting commits it as the table
in [What OK Commits](#what-ok-commits) says for its intent. A task is saved as a draft, since a
note carries no launch options. A project or spec is a draft and never approved. Distilling
commits nothing by itself.

_Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

## Measurements

- Intent accuracy over all parsed surfaces together, also reported per surface, on a fixture of
  feedback, task, project, spec and question utterances. _Approved 2026-11-26 by Zahary Karadjov (S-1, G13; relayed by voice-mgr)._
- `TaskDraft` field accuracy against a key, and the structuring latency.
- Anchoring accuracy, per anchor source, with and without gaze.
- Distilling, on a fixture of notes with a key: proposal intent accuracy, merge precision and
  recall, and the share of notes no proposal cites. _Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

The bars a parser must meet before it ships, as starting points that evidence may revise:

- **Intent accuracy:** at least 90 %, on typed and on spoken input each, and no project or spec
  draft approved by the parse alone.
- **`TaskDraft` structuring:** at least 85 % of the key's fields right, and no invented value (a
  field value that is in neither the dictation nor its context). _Approved 2026-12-07 by ZK (VUC milestones-to-specs)._

## Cross-References

- [Voice Read-Back](Voice-Read-Back.md) — what the user confirms before a commit.
- [Voice Transcription](Voice-Transcription.md) — the corrected text the intent is parsed from.
- [Voice Activation](Voice-Activation.md) — where an always-on wake goes.
- [Eye Tracking](Eye-Tracking.md) — gaze anchors.
- [Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md) — RS-AREQ11's comment form.
- [WebUI-Task-Details-Page.md](WebUI-Task-Details-Page.md) — the composer.
- [CLI/task.md](CLI/task.md) — `ah task --voice-input`.
- [Communication Channels](Communication-Channels.md) — memos, channel voice messages and rough notes.
- [Phone-PWA.md](Phone-PWA.md) — the phone's voice-note capture.
- [Spec-Writing.md](Spec-Writing.md) — draft status.
