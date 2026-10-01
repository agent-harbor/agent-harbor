---
status: Draft
last_updated: 2026-10-01
---

# Design-First Product Development

## Summary

When a user asks for a software product to be built — or for an existing one to be
changed — the agent's **first deliverable is something the user can look at**, not a
research report and not a feature catalog. Research starts immediately and runs in
the background, but a visual mockup is rushed to the front and used as the
instrument for discovering what the user actually meant.

The mockup is delivered as an asynchronous feedback request
([Agent-Feedback.md](Agent-Feedback.md)) and asks one question: *is this what you
had in mind?* While the user considers it, research continues — speculatively,
across the answers the user might give — and each answer prunes it.

## Why the mockup comes first

Research narrows a space of possibilities. A mockup tests whether the space is the
right one.

That asymmetry is the whole argument. An agent can research a product thoroughly
and produce an excellent feature catalog for **the wrong product**, and nothing in
the research will reveal the error, because every step was consistent with the
misunderstanding at the start. Showing the user a picture is the cheapest available
test of the premise, and it is cheap in a way that matters: a mockup is a few HTML
files, while a feature catalog represents hours of research the user may discard in
one sentence.

So the ordering principle is: **the earliest possible test of the premise beats the
most thorough elaboration of it.**

### What this changes

[Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) § "Phase 5:
Feature Catalog → Milestone Planning" already calls for mockups, but places them
after the pipeline:

> For UI-heavy projects, early milestones create UI mockups using Storybook […]
> User feedback on mockups is collected via the feedback mechanism

Early *milestones* is late. By then Phase 1 research has run, the catalog has been
refined, and the user has prioritized it in Phase 4 — all of it conditioned on an
untested premise, and the catalog the user prioritized was itself shaped by
assumptions a mockup would have corrected. This specification moves the first
mockup ahead of Phase 4 and runs it concurrently with Phase 1, without removing the
Storybook mockups that later milestones still produce. The early artifact is a
throwaway probe; the Storybook stories are production lineage. They are different
things that happen to look alike.

## Speculative research, pruned by answers

Waiting for a human is dead time only if nothing else is running. While a feedback
request is outstanding, research continues on **every branch the answer might
open**, and arriving answers prune the tree rather than starting it.

This is affordable for the same reason the rest of Agent Harbor's concurrency is:
sessions are cheap and isolation is copy-on-write, so exploring four possible
answers costs four branches rather than four checkouts. A speculative branch whose
premise the user rejects is discarded at the cost of the work already done, not at
the cost of the serialized delay that asking-then-researching would have incurred.

Two consequences:

- **Answers reshape the remaining research, not only the feature catalog.** A reply
  that rules out a whole direction should cancel the sessions exploring it, not
  merely annotate the catalog.
- **The feature map presented to the user is downstream of the feedback.** The
  catalog the user eventually prioritizes must reflect what they said about the
  mockups; a catalog assembled before the feedback and then patched is the failure
  this design exists to prevent.

## Two entry paths

### A new product

Start research across its facets and, concurrently, produce a visual mockup of the
product's primary screens from the user's description alone. Ask whether it matches
their intent. Expect to be wrong, early, cheaply.

### An existing product to be modified

**The first order of business is a screenshot-grabbing process**, so that mockups
are derived from the software as it actually is rather than from an agent's guess
about it. Screens are captured through Agent Harbor's desktop-automation
capability, which provides `desktop_screenshot` for exactly this.

Note that this inverts that capability's usual guidance. The Desktop-Automation
skill tells agents to prefer the accessibility tree and to use screenshots "for
visual verification only" — correct when the goal is *understanding* a UI, and
wrong here, where the goal is *visual source material*. Both uses are legitimate
and the skill should say which is which.

Mockups are then prepared from that source material as HTML or another suitable
format.

#### The disclaimer is mandatory

A mockup derived from a user's own software will look almost right, and every place
it is approximate will read as a defect or a regression rather than as an
approximation. The user has not agreed to a redesign and will not expect one.

So every such mockup carries a clear, unmissable statement that it is a **visual
mockup, not a precise rendering of the existing product**, and that differences
from the real screens are artifacts of the mockup rather than proposed changes.
This is a requirement of the artifact, not a courtesy: without it the feedback the
user gives is about the wrong thing.

## Delivery, and why it must be sophisticated

### Reaching the user

A feedback request is announced by a **desktop notification**. Activating it opens
either the Agent Harbor UI or a popup anchored to the tray icon — the user's choice
of weight, for the same request.

This must work when the agent is running on another machine. The user is at a
workstation; the session may be on an executor elsewhere. The client–server–executor
plumbing is responsible for that, and the agent authoring the request must not have
to know where it is running. Agent-Feedback's § "Upload content files (optional,
remote agents)" already anticipates the remote case for content; the notification
and the interaction surface need the same treatment.

### Collecting the answer

"This isn't quite right" is not actionable. A pointer to a region plus two words
usually is. The feedback surface therefore has to support more than text:

- **Drawing on the design** — marking, circling, crossing out.
- **Comments anchored to a location**, so the remark and the thing it concerns
  arrive together.
- **Comparison across variants**, since the common case is several candidate
  designs rather than one.

The point of this sophistication is not polish. It is that the quality of the
answer bounds everything downstream, and an unanchored sentence costs a round trip
to disambiguate — which, with a human in the loop, is the most expensive thing in
the system.

## What exists and what is missing

Already specified and built out:

- The feedback subsystem, with `image` attachments for "screenshots, mockups,
  charts, diagrams", iframe rendering with a `postMessage` protocol, the
  request/wait/respond lifecycle, withdrawal, remote content upload, and SDK
  wrappers ([Agent-Feedback.md](Agent-Feedback.md)).
- Screen capture, via the desktop-automation capability's `desktop_screenshot`.
- Mockups in later milestones as Storybook stories
  ([Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) § Phase 5).

Not specified anywhere, and therefore the work this design requires:

1. **Annotation.** No specification covers drawing on an attachment or anchoring a
   comment to a location; the feedback types are text, choice and structured
   responses.
2. **Desktop-notification delivery and the tray popup.** Agent-Feedback routes
   notifications to "the user's active channel (Slack, Telegram, voice)" and says
   nothing about a desktop notification or a tray-anchored surface.
3. **The screenshot-to-mockup pipeline** for an existing product, including where
   captures are stored and how a mockup records which screen it derives from.
4. **The disclaimer as an enforced property** of a derived mockup rather than a
   habit of whoever wrote it.
5. **Speculative research that prunes.** Nothing expresses "explore all four
   answers now and cancel three when the user replies".

## Cross-references

- [Agent-Feedback.md](Agent-Feedback.md) — the request/response subsystem this
  design leans on entirely.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) — the phase
  ordering this design amends, and § "Human Feedback Integration".
- [Agent-Question-Automation.md](Agent-Question-Automation.md) — when a question
  may be answered without the user.
- [Communication-Channels.md](Communication-Channels.md) — the existing routing
  for feedback announcements.
