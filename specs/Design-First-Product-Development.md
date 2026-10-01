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
after the pipeline and names one tool:

> For UI-heavy projects, early milestones create UI mockups using Storybook […]
> User feedback on mockups is collected via the feedback mechanism

Early *milestones* is late. By then Phase 1 research has run, the catalog has been
refined, and the user has prioritized it in Phase 4 — all of it conditioned on an
untested premise. This specification moves the first mockup ahead of Phase 4 and
runs it concurrently with Phase 1.

It also separates two things that passage conflates: the medium for asking early
questions, and the place long-term design work lives.

## Two stages

### Stage 1 — HTML, through the feedback mechanism

Early feedback requests are **HTML**, delivered as Agent Harbor feedback requests.

HTML is the right early medium because it is the most expressive one agents are
genuinely fluent in: an agent can produce a convincing screen in a single artifact,
with no project scaffolding, no build step, no component conventions to honour and
nothing to maintain afterwards. A throwaway HTML screen costs minutes, which is
what makes asking early affordable.

So the feedback subsystem should treat HTML as a **first-class medium to build
around**, not as one attachment type among several. Its iframe rendering and
`postMessage` protocol ([Agent-Feedback.md](Agent-Feedback.md) § "Iframe rendering
and the `postMessage` protocol") are already the right foundation; the richer the
HTML surface is — interactive, annotatable, several variants side by side — the more
each round trip is worth.

### Stage 2 — a durable design workspace, once the designs are mostly clear

When the designs have largely settled, the agent **implements a workspace where the
long-term design work is captured**: Storybook, the IsoNim editor, or an equivalent
component-isolation environment. Follow the project's existing stack rather than
importing a tool it does not use; `ah-lib/guides/Visual-Design-Iteration.md`
§ "Component Isolation for Visual Testing" already treats this as a choice among
equivalents.

The order matters in both directions:

- **Not before.** Scaffolding a design workspace while the premise is still open
  spends build setup on screens that may be discarded, and biases later discussion
  toward whatever has already been built.
- **Not later.** Once the design is broadly agreed, continuing with throwaway HTML
  means the design work has nowhere to accumulate, and each refinement starts over.

The gate is "mostly clear", not "finalized" — the workspace is where remaining
refinement happens, so it should exist before the details are settled.

## Speculative research, pruned by answers

Waiting for a human is dead time only if nothing else is running. While a feedback
request is outstanding, research continues on **every branch the answer might
open**, and arriving answers prune the tree rather than starting it.

This is affordable for the same reason the rest of Agent Harbor's concurrency is:
sessions are cheap and isolation is copy-on-write, so exploring four possible
answers costs four branches rather than four checkouts. A speculative branch whose
premise the user rejects is discarded at the cost of the work already done, not at
the cost of the serialized delay that asking-then-researching would have incurred.

The consequence that matters is about *research*, not about documents:

- **An answer reshapes the remaining research.** A reply that rules out a whole
  direction should cancel the sessions exploring it, not merely be recorded.

The feature map itself is a **living document**, so when it first lands does not
matter. It may be created downstream of the feedback or created earlier and edited
as answers arrive; both are fine, because it is expected to keep changing. What
must not happen is research continuing down a direction the user has already
excluded.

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

### Answer on the channel the task arrived on

A feedback request goes back **on the channel the work came in on**. A user who
started a task from the tray launcher should be asked there; one who started it in
Slack should be asked in Slack. Reaching for a different surface because it is
richer makes the request arrive somewhere the user is not looking.

This requires the channel's capabilities to be **modelled honestly**, because the
channels differ enormously in what they can render.
[Communication-Channels.md](Communication-Channels.md) § "Abstract
`CommunicationChannel` Trait" already has the foundation —
`ChannelCapabilities` with `supports_rich_content` ("HTML, markdown rendering"),
`supports_attachments`, `supports_realtime` and `supports_threading`, returned by
`capabilities()`. Two things are missing from it:

- **Annotation is not a modelled capability.** Whether a channel can let the user
  draw on a design is exactly what decides if an annotated request is deliverable
  there, and it is not expressible.
- **The launcher and tray are not channels.** The built-in list is CLI, WebUI and
  REST API, with Slack, Email and Voice as future channels. The tray icon exists and
  is implemented, and the keyboard-shortcut prompt box
  ([Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md)) is expected to be how
  **most** users start work — so the dominant entry point is absent from the model
  that decides how to answer it.

An agent should not degrade a request to the lowest common denominator. It asks for
what the question needs, and the channel either supports it or the request is
delivered as an announcement with a link to a surface that does.

### The launcher channel gets the richest surface

The keyboard-shortcut prompt box is a local, interactive, graphical channel, so a
request originating there is entitled to the full treatment: the tray popup or the
Agent Harbor app, with interactive HTML, annotation and variant comparison. This is
the opposite of a lowest-common-denominator design — the expected common case is
also the most capable one, and the design should exploit that rather than average
it away.

Delivery must work when the agent runs elsewhere. The user is at a workstation; the
session may be on an executor on another machine. The client–server–executor
plumbing is responsible for that, and the agent authoring the request must not have
to know where it is running. Agent-Feedback's § "Upload content files (optional,
remote agents)" already anticipates the remote case for content; the announcement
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
- Component-isolation workspaces as a choice among equivalents
  (`ah-lib/guides/Visual-Design-Iteration.md` § "Component Isolation for Visual
  Testing"), and mockups in later milestones
  ([Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) § Phase 5).
- The tray icon, and channel capability reporting via `capabilities()`
  ([Communication-Channels.md](Communication-Channels.md)).

Not specified anywhere, and therefore the work this design requires:

1. **Annotation.** No specification covers drawing on an attachment or anchoring a
   comment to a location; the feedback types are text, choice and structured
   responses.
2. **Channel symmetry and capability modelling.** Nothing says a request returns on
   the channel the task arrived on. `ChannelCapabilities` cannot express annotation,
   and the launcher and tray — the expected dominant entry point, already
   implemented — are not modelled as channels at all.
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
