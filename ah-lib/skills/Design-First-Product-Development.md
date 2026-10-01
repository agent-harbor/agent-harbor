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
per plausible answer, and cancel the ones the reply rules out.

Do not assemble the feature map before the feedback and then patch it. The answers
shape what the map *contains*, not just its priorities.

---

## Two starting points

### A new product

Produce a mockup of the primary screens from the user's description alone, and ask
whether it matches their intent. Expect to be wrong. Being wrong here costs one
round trip; being wrong after the plan costs the plan.

### An existing product to change

**First, capture its screens.** Use the desktop-automation capability's
`desktop_screenshot` to collect the real UI, then build mockups from that source
material rather than from your guess about what their software looks like.

Note this inverts the usual guidance. The Desktop-Automation skill says to prefer
the accessibility tree and use screenshots "for visual verification only" — right
when you are *understanding* a UI, wrong here, where you need *visual source
material*.

#### Always disclaim a derived mockup

A mockup built from someone's own software looks almost right, so every place it
approximates will read to them as a bug you introduced or a redesign they did not
ask for. State plainly, on the artifact:

> This is a visual mockup, not a rendering of your actual product. Differences from
> your real screens are artifacts of the mockup, not proposed changes.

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

Then let go. The request is asynchronous by design — do not block on it, and do not
poll it. Keep working, and handle the answer when it arrives.

---

## In the Agent Harbor repository

The principle and its reasoning are in
[`specs/Design-First-Product-Development.md`](../../specs/Design-First-Product-Development.md);
the feedback subsystem is `specs/Agent-Feedback.md`. Parts of the loop above are not
built yet — annotation, desktop-notification and tray delivery, the
screenshot-to-mockup pipeline, the enforced disclaimer, and pruning speculative
research — and are tracked in
`milestones/2026-10-01-design-first-product-development.milestones.org`. Until they
land, deliver mockups as `image` or HTML attachments, write the disclaimer into the
artifact yourself, and treat the ordering as the part that matters most.
