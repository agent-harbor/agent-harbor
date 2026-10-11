---
status: Draft
last_updated: 2026-10-09
---

# Design-First Product Development

## Summary

When a user asks for a software product to be built — or for an existing one to be
changed — the agent's **first deliverable is something the user can look at**, not a
research report and not a feature catalog. Research starts immediately and runs in
the background, but a visual mockup is rushed to the front and used as the
instrument for discovering what the user actually meant.

The mockup is delivered as an asynchronous feedback request
([Agent-Feedback.md](Agent-Feedback.md)) and asks one question: _is this what you
had in mind?_ While the user considers it, research continues — speculatively,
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

Early _milestones_ is late. By then Phase 1 research has run, the catalog has been
refined, and the user has prioritized it in Phase 4 — all of it conditioned on an
untested premise. This specification moves the first mockup ahead of Phase 4 and
runs it concurrently with Phase 1, and Long-Horizon-Task-Execution's phase
ordering is amended to match (§ "Research & Feature Discovery" → "The first
mockup"). The Storybook mockups of later milestones stay where they were: they
are the second stage below, not the first. `ah exec design-first` runs the
amended order: one research session per Phase 1 facet and the first-mockup
session are launched together, the mockup is put to the user the moment it
exists, Phase 4 prioritization is asked only after it, and the Phase 5 plan is
refused unless it stands up the durable design workspace whose first stories
are the agreed mockup.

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

The consequence that matters is about _research_, not about documents:

- **An answer reshapes the remaining research.** A reply that rules out a whole
  direction should cancel the sessions exploring it, not merely be recorded.

### How a speculation runs

The question is an `options` feedback request whose options are the candidate
answers; `ah exec speculate` raises one (`--question` with an `--answer
<id>=<label>` per candidate) or explores one already pending (`--feedback <id>`).

1. **The speculation is recorded on the request.** The request carries the set
   of candidate answers under exploration and the session exploring each
   ([Agent-Feedback.md](Agent-Feedback.md) § "Speculative exploration"),
   written before the first branch launches and after every change. It is a
   fact a reader GETs, not something implicit in which sessions happen to be
   running — which would be unreadable the moment one of them exits.
2. **Each candidate answer is researched in a workspace of its own.** Branches
   explore answers that exclude one another, so they must not see each other's
   edits; each sub-session asks for its own working copy (`--working-copy`,
   isolated by default), which the daemon provisions and holds.
3. **Speculation is bounded.** Branches are cheap, not free: each holds a
   workspace until it is pruned or kept. At most `--max-concurrent` candidate
   answers (default 4, at most 64) hold a branch at once; the excess is queued,
   recorded as `queued`, and launched only if the answer keeps it.
4. **The answer prunes.** Every session exploring an excluded answer is
   cancelled through the daemon, which stops its agent and releases its
   workspace — a branch whose turn has already ended still holds its workspace
   until then, so it is cancelled too. A queued excluded answer is never
   launched. A cancellation the daemon refuses is a failure, and the record is
   not written to claim the branch pruned.
5. **The answer re-aims what survives.** A kept direction's research is driven
   on with a narrowed brief naming what the user chose, what they ruled out,
   and their comment. A speculative session is one agent turn, so the narrowed
   brief is the next turn of the same work: a continuation of the kept session
   (`continuesFrom`) that runs in the workspace that session holds
   (`workingCopy: "inherit"`) once its turn has ended, and takes over holding
   it. A kept answer that was still queued starts on the narrowed brief
   directly. The record names each continuation (`continuationId`).
6. **A withdrawn or expired question prunes everything.**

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
capability with a **capture pass** (`ah desktop capture-pass`,
[Computer-Use/Skills/Desktop-Automation.md](Computer-Use/Skills/Desktop-Automation.md)
§ "Gathering visual source material"): the agent writes the routes that reach each
screen of the running application, and the pass captures every distinct screen
once, recording every route that reached it — a screen reached two ways records
both — so a capture can always be traced back to how a person opens that screen.

The captures land in the feedback content directory's own layout
(`assets/captures/<screen>.png`, with the manifest at `data/captures.json`;
[Agent-Feedback.md](Agent-Feedback.md) § "Captured screens"), so they attach to a
request as they stand. A mockup built from a capture names it in its attachment's
`sourceCapture`, and every mark the user draws on the mockup comes back carrying
that same `sourceCapture`: an annotation on a mockup is always relatable to the
real screen it is about.

A capture that cannot be real is refused rather than returned. A display that
cannot be captured — none, one whose compositor is gone, or on macOS no logged-in
GUI session or no Screen Recording permission — is an error naming the reason, and
a frame that decodes to a single color is rejected rather than stored, because an
agent shown a black rectangle will believe it is looking at a sparse UI. Capture
works headless where the platform allows it: on Linux in the headless compositor
`ah desktop session new` starts; macOS has no headless capture.

Note that this inverts that capability's guidance for _understanding_ a UI. The
Desktop-Automation skill tells agents to prefer the accessibility tree and to use
screenshots for visual verification only _while understanding a UI_, and separately
how to gather _visual source material_. Both uses are legitimate, and the skill says
which is which.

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

So it is enforced on the artifact rather than requested of its author
([Agent-Feedback.md](Agent-Feedback.md) § "Derived mockups"). A derived mockup's
attachment is marked `derived`, and the marker's only content is the disclaimer,
whose text the contract fixes — it states both halves, and no request can carry
a version that drops one. A mockup that names the capture it was built from
(`sourceCapture`) is derived by definition and carries the marker whether or not
the agent set it. The marker without its disclaimer is refused when the request
is created, and refused again by the shared renderer every surface draws through,
so neither the server nor any one surface is the last line of defence. The
disclaimer is shown, impossible to miss, wherever the request appears: on the mockup in
the WebUI and the Agent Harbor app, under the question in the editor
extensions' feedback banner, on the tray's menu and in its notification, and in
the message a chat channel receives.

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
- Screen capture, via the desktop-automation capability's `desktop_screenshot`,
  and the capture pass that turns an existing product into mockup source material
  (`ah desktop capture-pass`; see "An existing product to be modified").
- Annotation over image and rendered-HTML attachments, with anchored comments and
  variant comparison ([Agent-Feedback.md](Agent-Feedback.md) § "Annotations").
- Channel symmetry and capability modelling, the launcher and tray included
  ([Communication-Channels.md](Communication-Channels.md) § "Channel Symmetry").
- The disclaimer as an enforced property of a derived mockup: one field pair on
  the wire, implied by `sourceCapture`, refused at creation and at render, and
  shown on every surface ([Agent-Feedback.md](Agent-Feedback.md) § "Derived
  mockups").
- Speculative research that explores every candidate answer and prunes on
  reply: the exploration recorded on the request, a workspace per branch,
  the concurrency bound with the excess queued, pruning by cancellation through
  the daemon, and kept directions continued under the narrowed brief (§ "How a
  speculation runs"; `ah exec speculate`).
- The first mockup concurrent with Phase 1 and ahead of Phase 4, with the later
  Storybook mockups kept ([Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md)
  § "The first mockup"; `ah exec design-first`).
- Component-isolation workspaces as a choice among equivalents
  (`ah-lib/guides/Visual-Design-Iteration.md` § "Component Isolation for Visual
  Testing"), and mockups in later milestones
  ([Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) § Phase 5).
- The tray icon, and channel capability reporting via `capabilities()`
  ([Communication-Channels.md](Communication-Channels.md)).

Nothing this design requires remains unspecified. The delivery plan, and the
record of how each piece landed, is
`milestones/2026-10-01-design-first-product-development.milestones.org`.

## Cross-references

- [Agent-Feedback.md](Agent-Feedback.md) — the request/response subsystem this
  design leans on entirely.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) — the phase
  ordering this design amends, and § "Human Feedback Integration".
- [Agent-Question-Automation.md](Agent-Question-Automation.md) — when a question
  may be answered without the user.
- [Communication-Channels.md](Communication-Channels.md) — the existing routing
  for feedback announcements.
