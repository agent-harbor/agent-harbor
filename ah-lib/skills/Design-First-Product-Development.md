---
name: design-first-product-development
description: Build or change a software product by getting a visual mockup in front of the user before elaborating a plan, collecting annotated feedback asynchronously while research runs in the background. Use when the user asks for a product, app, site or tool to be built, when they ask for an existing product's UI or behaviour to be changed, or whenever a task's success depends on what the user pictured rather than on what they literally said.
---

<!-- cspell:words mockups -->

## Design-First Product Development

When someone asks for a product to be built, the temptation is to research
thoroughly and come back with a plan. Resist it. **Your first deliverable is
something they can look at.**

### Why

Research narrows a space of possibilities. A mockup tests whether the space is the
right one.

You can research a product thoroughly, produce an excellent feature catalog, and be
describing **the wrong product** — and nothing in the research will tell you,
because every step was consistent with the misunderstanding you started from.
Showing the user a picture is the cheapest test of your premise, and it is cheap
asymmetrically: a mockup is a few HTML files, while a feature catalog is hours of
work they may discard in one sentence.

So: **the earliest test of the premise beats the most thorough elaboration of it.**

Research still starts immediately. It runs in the background while the user looks at
your mockup. You do not choose between them; you order them.

---

## The loop

```
1. Start research.                      (background, immediately)
2. Rush out a visual mockup.            (foreground, first deliverable)
3. Ask: "is this what you had in mind?" (async feedback request)
4. While they think: keep researching every answer they might give.
5. Their answer prunes the research and shapes the feature map.
6. Only then elaborate the plan.
```

Step 4 is the part agents skip. Waiting for a human is dead time only if nothing
else is running — and in Agent Harbor, isolation is copy-on-write, so exploring four
possible answers costs four branches rather than four checkouts. Launch a session
per plausible answer, and cancel the ones the reply rules out. Cancelling matters
more than launching: research that continues down an excluded direction is the
waste this is meant to avoid.

Do not hand-roll it. Ask the question as an `options` request whose options are the
answers you would research, and let Agent Harbor run the speculation:

```bash
ah exec speculate --question "Who is this for?" \
  --answer solo="Individuals" --answer team="Small teams" --answer family="Families" \
  --max-concurrent 3 "A habit tracker people keep using"
# or, for a request you already raised:
ah exec speculate --feedback <id> "<brief>"
```

It researches each answer in a workspace of its own, at most `--max-concurrent` at a
time (the rest wait in a queue and only start if the answer keeps them), records on
the request which session explores which answer, and when the user replies it
cancels the sessions the answer ruled out — releasing their workspaces — and drives
the kept direction on with a narrowed brief that says what was chosen and what was
ruled out. A queued answer the reply rules out never starts. Read the request's
`exploration` to see where everything stands; it stays readable after the
sessions it names are gone.

For a new product, `ah exec design-first "<what they asked for>"` runs the whole
opening in this order: research facets and the first mockup together, the mockup
question the moment the mockup exists, prioritization of the features only after
it, and a plan that keeps the durable design workspace.

The feature map is a living document, so do not agonize over when it first lands.
Create it before the feedback and edit it, or create it afterwards — either is fine,
because it will keep changing.

## Two stages, two artifacts

**Early: HTML, through the feedback mechanism.** HTML is the right medium for asking
because it is the most expressive one you are genuinely fluent in — a convincing
screen in a single artifact, no scaffolding, no build step, nothing to maintain. A
throwaway HTML screen costs minutes, and that is what makes asking early
affordable.

**Once the designs are mostly clear: build the durable workspace.** Then implement
somewhere the long-term design work can accumulate — Storybook, the IsoNim editor,
or an equivalent component-isolation environment, following whatever stack the
project already uses. Not before, because scaffolding spends setup on screens that
may be discarded and biases discussion toward whatever exists; not later, because
throwaway HTML gives refinement nowhere to accumulate and every round starts over.
The gate is "mostly clear", not "finalized" — the workspace is where the remaining
refinement happens.

---

## Two starting points

### A new product

Produce a mockup of the primary screens from the user's description alone, and ask
whether it matches their intent. Expect to be wrong. Being wrong here costs one
round trip; being wrong after the plan costs the plan.

### An existing product to change

**First, capture its screens.** Run a capture pass (`ah desktop capture-pass`;
the Desktop-Automation skill's "Gathering visual source material" says how) over
the running product, straight into the feedback content directory you will ask
with, and build mockups from those captures rather than from your guess about
what their software looks like. The pass records the route to every screen, and
its `data/captures.json` gives each screen a ready-made attachment and a
`sourceCapture` value. Put that `sourceCapture` on every mockup you derive from
the screen: the user's marks on the mockup come back carrying it, so you can tell
which real screen each remark is about.

Note this is the _source-material_ use of screenshots. The Desktop-Automation
skill's "visual verification only" rule is for _understanding_ a UI, and does not
apply here. If the pass refuses — no display, a blank frame, no GUI session — fix
the cause; never substitute a blank image or a screenshot of something else.

#### Always mark a derived mockup

A mockup built from someone's own software looks almost right, so every place it
approximates will read to them as a bug you introduced or a redesign they did not
ask for. Mark every such mockup's attachment as derived, with its disclaimer:

```json
"derived": {
  "disclaimer": "This is a visual mockup, not a rendering of your actual product. Differences from your real screens are artifacts of the mockup, not proposed changes."
}
```

The text is fixed — copy it exactly (`DERIVED_MOCKUP_DISCLAIMER` in
`@agent-harbor/rest-client`); the server refuses the marker with any other text
or none, and its error tells you the exact text. Every surface then shows the
disclaimer for you — on the mockup, in the tray, in the editor, in a chat
message — so do not paint it into the image as well. A mockup that names its
`sourceCapture` is marked automatically, but mark it anyway, and always mark a
mockup derived from anything else the user's product is known by (a screenshot
they sent, your knowledge of it), which nothing can mark for you.

Without it, the feedback you get is about the wrong thing, and you have spent the
most expensive resource in the loop — a human round trip — on noise.

---

## Asking well

Feedback requests carry rich attachments: images, rendered HTML, several variants in
one request. Use that.

- **Show, don't describe.** One rendered screen beats three paragraphs about it.
- **Offer variants.** Two or three candidate designs in a single request get you a
  comparison, which is a more reliable signal than a verdict on one design.
- **Ask one question.** "Is this what you had in mind?" is answerable. A list of
  eight questions about an unfamiliar mockup is not.
- **Make it cheap to be precise.** The surface supports marking the design and
  anchoring a comment to a location, so invite that: "circle anything that is
  wrong" gets you something actionable, where "let me know what you think" gets you
  a sentence you will have to ask about again.
- **Have a fork author the request.** The content directory of a `custom_form`
  or of a request with rich attachments is written by a sub-agent forked from
  your session (`ah agent command fork`), not by you. Give it the feedback kit's
  reference (`feedback-kit.md`, `/api/v1/feedback-kit.md`) and templates
  (`assets/feedback-kit/templates/`, start from the nearest); it renders the
  result in a headless browser, reviews the screenshots
  (`ah-lib/guides/Visual-Design-Iteration.md`), creates the request and returns
  its id. Your context keeps the question, not the HTML. A plain-text request
  needs no fork.

**Ask on the channel the task arrived on.** If the user started this from the
launcher, ask them there; if from a chat channel, ask there. A richer surface the
user is not watching is worse than a plainer one they are. Where the channel cannot
carry what the question needs, announce it there and link to a surface that can
rather than quietly flattening the request.

Then let go. The request is asynchronous by design — do not block on it, and do not
poll it. Keep working, and handle the answer when it arrives.

---

## In the Agent Harbor repository

The principle and its reasoning are in
[`specs/Design-First-Product-Development.md`](../../specs/Design-First-Product-Development.md);
the feedback subsystem is `specs/Agent-Feedback.md`. Everything this skill asks for
is built: annotation, channel-symmetric delivery, the capture pass, the enforced
derived-mockup disclaimer, speculative research that prunes on the reply
(`ah exec speculate`), and the first mockup ahead of prioritization
(`ah exec design-first`). The delivery record is
`milestones/2026-10-01-design-first-product-development.milestones.org`.
