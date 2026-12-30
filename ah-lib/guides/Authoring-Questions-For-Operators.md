# Authoring Questions for Operators

Read this before you ask the operator (or your manager) a question that
blocks your work. It says how to ask so the answer costs the operator as
little time as possible, and how to ask without blocking yourself. The
definitions it relies on are in [specs/Agent-Feedback.md](../../specs/Agent-Feedback.md);
this guide does not repeat them.

The operator: _"They should aim to save time for me by assembling HTML files
that collect relevant information for me, so I can make decisions more
effectively"_ (2026-12-16), and _"The guide should promote saving the operator
time by surfacing related relevant information and appropriate use of rich
media when the question can benefit from this (screenshots, videos, etc)"_
(2026-12-16 16:22).

## 1. Ask only what the specs and design principles leave open

- Check the governing spec, the product's approved `Design-Principles.md` (and
  shared organization Design Principles, excluding any clause marked `PENDING`),
  the milestones file, and earlier rulings first, using online state-of-the-art
  research to inform technical trade-offs (web research informs choices within
  requirements and approved principles and never acts as an authority of its
  own; a search query states the generic technical question only, never the
  workspace's code, internal names, paths, or private content). Within the
  consent boundary—never for security or sandbox loosening, credentials
  (minting, rotation, or provisioning), spending or billing, public
  publication, or requirement/principle approval—a question already settled by
  committed specs or approved Design Principles is not a question: follow the
  governing spec or principle, cite it alongside supporting research, and keep
  moving.
- A driver asks its manager, not the operator. Within that same consent
  boundary, the manager answers from committed specs or approved Design
  Principles (informed by online state-of-the-art research), or reframes the
  question as the remaining gap before it reaches the operator.
- Batch: one request with every open point of the same decision, not one
  request per point. When several questions across a campaign share one
  recurring trade-off, ask the underlying general Design Principle once rather
  than filing separate point questions.

## 2. Save the operator's time

- **Open with the situation.** Three to five sentences: the named personas,
  services or components, what is happening, and what each option does to
  them. No background the operator already knows.
- **Put the evidence in the question.** The table, the diff hunk, the measured
  numbers, the log lines that decide it. Mention files by path in plain text:
  the tooling packages each mentioned file with the request and shows it in a
  sidebar ([Referenced files](../../specs/Agent-Feedback.md#referenced-files)),
  so the operator never hunts across terminals.
- **Each option carries its implications and your recommendation**: what gets
  built or changes, what becomes hard to undo, which specs, campaigns or
  sessions it touches, and the source (spec section, research link) where it
  mattered.
- **Short.** The operator reads the situation and the options, not an essay.
  A spec change is shown as the diff of the real edit, never as a restated
  proposal.

## 3. Use rich media when it decides faster than words

- **Screenshots** of the real screen, the failing state, the before and after.
  Put them in `assets/` of the content directory, or capture them as
  [Captured screens](../../specs/Agent-Feedback.md#captured-screens).
- **Short videos or recordings** for behaviour over time: an animation, a
  flaky interaction, a terminal session.
- **Charts** for numbers: `<figure data-ah-chart='{"type":"bar", ...}'>`, no
  script needed ([The feedback kit](../../specs/Agent-Feedback.md#the-feedback-kit-a-stylesheet-and-declarative-helpers)).
- **Diagrams** (SVG in `assets/`) for structure and flows.
- **Side by side** with `ah-compare` cards when choosing between two or three
  candidates, at equal scale.
- **Mockups are labelled.** A mockup derived from the real product carries the
  fixed disclaimer ([Derived mockups](../../specs/Agent-Feedback.md#derived-mockups));
  never present a mockup as a capture.
- Add media only when it shortens the decision. Keep files small.

## 4. Choose the lightest form that works

- **A plain choice** (a prompt, a few options, yes/no, free text) needs no
  HTML. In the tmux fleet,
  `fleet-ask quick --title <t> --story <situation> --prompt <question> --option '<label> -- <implications>'...`
  renders a
  portable page itself (`--confirm`, `--text`, `--multi`, `--spec <json>`).
  In an Agent Harbor session, a structured feedback type
  ([Feedback types](../../specs/Agent-Feedback.md#feedback-types)).
- **A rich form** (charts, screenshots, comparisons, a custom layout):
  fork a sub-agent, as [Who authors a custom form](../../specs/Agent-Feedback.md#who-authors-a-custom-form-a-forked-sub-agent)
  says. Give it your context and this guide; it writes the content directory,
  targets [the portable subset](../../specs/Agent-Feedback.md#the-portable-subset-forms-that-render-without-a-browser)
  with [the feedback kit](../../specs/Agent-Feedback.md#the-feedback-kit-a-stylesheet-and-declarative-helpers),
  validates it (`fleet-ask validate <dir>`), submits it and returns only the
  request id. Your own context stays free of HTML and images.
- The portable subset in one line: semantic HTML elements, native form
  controls, `img` from `assets/`, the kit's classes and `--ah-*` tokens, a
  small CSS subset, `<button data-ah-submit>`, and no script of your own. A
  page outside it still works in a browser, but terminal clients show only its
  title.

## 5. Ask asynchronously, then keep working

- Submit and continue with whatever does not depend on the answer; if nothing
  can proceed, say so and end the turn. The answer arrives as a pointer on
  `ah agent notifications`; read it with `fleet-ask show <id>` (or the
  feedback request in an Agent Harbor session).
- **Revise in place** when the operator comments or you learn more: edit the
  page with your own file tools (`fleet-ask checkout <id>` prints it), then
  `fleet-ask push <id> --note "<what changed>"`. Every surface reloads it
  ([Comments and in-place revisions](../../specs/Agent-Feedback.md#comments-and-in-place-revisions)).
- **Boost rarely.** Pass `--priority-boost --boost-reason "<why>"` only when
  the answer unblocks several lanes or has a short window. It moves the question
  one level sooner, never to `urgent`, which only the operator sets; the session's
  own priority does the rest ([Next-Item Selector](../../specs/Inbox-Prioritization.md#next-item-selector)).
  A manager clears an unjustified boost when triaging.
- A harness's synchronous question tool (`AskUserQuestion`, `ask_question`,
  `request_user_input`) can be turned into the same asynchronous request:
  `fleet-ask submit-from-tool --tool <name> --payload-file <f> --unlink`.
- Ask in the terminal or chat only when the tooling fails, and report the
  failure (the command and its output) to your manager so it is fixed.
