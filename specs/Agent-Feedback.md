---
title: Agent Feedback Subsystem
status: Draft
last_updated: 2026-12-26
---

<!-- cspell:ignore prenents implemneted configurators WINBOX anwering changable -->

# Agent Feedback Subsystem

This is the single source of truth for how Agent Harbor agents request human
feedback and how that feedback is delivered, persisted, and routed. It
covers four orthogonal concerns:

1. The **feedback model** — types, attachments, options, response shapes.
2. The **content layer** — agent-prepared HTML / images / videos served
   from `.ah/feedback/{taskId}/{feedbackId}/`, displayed by the WebUI
   inside a sandboxed iframe.
3. The **iframe protocol** — how the agent-authored HTML communicates with
   the WebUI parent (`postMessage` envelope, helper library, security
   model).
4. The **wire contract and language wrappers** — the REST endpoints
   themselves, plus the thin TypeScript / Python helpers agent code uses
   to call them ergonomically.

> **Terminology note.** Agent Harbor has two SDKs.
>
> - **AgentHarborSDK** — language wrappers (TypeScript, Python) covering
>   the full REST API in [REST-Service/API.md](REST-Service/API.md).
>   Used by external integrators, the WebUI, the CLI, and custom agents
>   that need full control.
> - **TaskOrchestrationSDK** — the narrower subset given to the Manager
>   Agent for managing a partially-pre-configured task. See
>   [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md).
>
> Feedback is one capability exposed by both SDKs. The TypeScript /
> Python wrappers described later in this document are the feedback
> bindings within those SDKs — they are part of the SDK delivery, not a
> thing called "the SDK" on their own.

How an agent writes a question that saves the operator's time (the story,
the evidence, rich media, the lightest form, asking asynchronously) is the
guide [ah-lib/guides/Authoring-Questions-For-Operators.md](../ah-lib/guides/Authoring-Questions-For-Operators.md);
this spec defines what it relies on.

The REST endpoints that back this design live in
[REST-Service/API.md §Feedback](REST-Service/API.md#feedback). The execution
narrative — where in the long-horizon loop feedback fits — lives in
[Long-Horizon-Task-Execution.md §Human Feedback Integration](Long-Horizon-Task-Execution.md#human-feedback-integration).

## Why a dedicated subsystem

Most agent prompts can be answered with a sentence. Some can't. Examples
from real long-horizon runs:

- "We can ship the new dashboard with either a left sidebar or a top nav
  bar — here are screenshots and live previews of each. Which do you want?"
- "I want to migrate the auth module. Before I touch 47 files, please
  confirm the plan. Here's a diff, a dependency graph, and the test plan."
- "I've identified three candidate refactors. Here's a chart comparing
  build-time / runtime / readability for each. Pick one or none."
- "Drag the slider to pick a memory budget for the new service. The
  cost/throughput chart updates live."

These need richer presentation than a text answer can carry: visual
comparisons, side-by-side previews, interactive forms. They also need a
durable record — the agent's audit trail must remember what the user was
shown and what they decided. The feedback subsystem exists to support
all of that with one shape, so the TaskOrchestrationSDK is small, the WebUI has one
renderer, and the server has one set of endpoints.

## Requirements

Stated by the operator on 2026-12-16, relayed by agy-cloud-mgr (operator-requests
ledger R78 and R79). Namespace `AFB`. Only the operator changes these; the design
below serves them.

### AFB-REQ1: A request carries the files it mentions, shown in a sidebar

Every file a feedback request's content mentions is packaged with the request as a
snapshot, and every surface that shows the request lists those files in a sidebar
beside the form and opens one when its mention is clicked. Operator, verbatim: "Is it
possible to create some kind of automation that will package all mentioned files in
the HTML document with the submitted question, so we can implement some kind of
sidebar where I will be able to display the mentioned files?" _Why:_ a decision page
cites code, specs and diffs, and the person deciding must read them without leaving
the page or finding the files by hand. _Observed:_ a request whose page cites five
files lists five snapshots in the sidebar, and clicking each mention opens its file at
the cited lines.

### AFB-REQ2: Mentions are found by the workspace's file-name recognizer, in plain text too

A mention is any path-shaped token in the page's visible text, plain or quoted prose
as well as code, recognized by the same whole-workspace file index that makes paths
clickable in session output ([Clickable-Identifiers.md](Clickable-Identifiers.md)
CLK-REQ1, CLK-REQ5, CLK-REQ9). Text that names no file of the workspace is not a
mention. Operator, verbatim: "I think files are quite often just mentioned as plain
text or quoted. We need some kind of generic file name recognizer to find them. agent
harbor itself has a similar spec. It looks for filenames within the whole workspace".
_Why:_ agents cite files the way they write, and one recognizer keeps the feedback
form and the session viewers from disagreeing about what a path is. _Observed:_ a page
citing `link_resolver.rs`, `"specs/Agent-Feedback.md"` and `ask/tui.nim:10-20` in
prose packages all three; English prose and names of missing files package nothing.

### AFB-REQ3: Requests work across hosts

A request asked from any host of a deployment, whatever executor or machine the
asking session runs on, reaches the surfaces that serve it with all its content and
referenced files, and its answer, comments and revisions come back to that session.
Operator, verbatim: "Please note that the solution we are developing here must work
across the fleet". _Why:_ the person answering works in one place while the askers
run everywhere. _Observed:_ a request asked from a remote executor shows its
snapshots in the WebUI, and its answer reaches the session there.

### AFB-REQ4: A comment reaches the asker without answering the request

The comment field of every feedback surface can send a message to the session that
asked, without answering: the request stays pending, and the comment is delivered to
that session in real time on its notification channel
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) ANC-REQ7). Operator,
verbatim: "The 'Comment' strip at the bottom of each question should allow me to send
a message to the agent that posted the question without answering it." _Why:_ a
question that lacks something is cheaper to fix by asking the agent than by answering
it badly. _Observed:_ a comment on a pending request shows on the session's
`ah agent notifications` within seconds, and the request is still pending.

### AFB-REQ5: The asker revises a pending request in place, and every surface reloads it

The session that asked can replace a pending request's question, options, content
and referenced files in place; each replacement is a new revision of the same
request, and every surface showing it reloads to the new revision at once, keeping
what the person had typed in fields the revision did not change. Operator, verbatim:
"The agent should be able to edit in place the question which should result in
automatic reloading in the UIs". _Why:_ a clarified question keeps its place, its
comment thread and the person's draft, instead of arriving as a second request.
_Observed:_ revising an open request reloads it in the WebUI and the terminal client
within a second, with revision 2 shown and the draft in an unchanged field kept.

### AFB-REQ6: FastHTML supports `<video>` and allows author scripting

The portable subset (FastHTML) supports `<video>` (and `<source>`, with standard playback/poster attributes) so video-review questions render without falling back to web-only, and allows inline/content-directory `<script>` so forms whose interactivity strongly improves a decision remain portable. Operator, 2026-12-18 (`q-20261217T231142-49bb0b`), verbatim: "I think it's important that videos are supported in FastHTML As I said previously, scripting should also be allowed." (Extending UIK-REQ4, 2026-12-17: agents still prefer declarative markup/charts by default and use script only when interactivity strongly enhances decision-making.) _Why:_ short screen recordings and interactive parameter controls are often the fastest way for an operator to verify a change; forcing them out of FastHTML blocks native and terminal review. _Observed:_ `<video>` with local/content-directory sources and inline/local `<script>` pass `validatePortableForm` (external script URLs and unknown `ah-` classes remain violations), `notice-video` and `chart-with-control` validate as portable, and FastHTML renders `<video>` (poster/frame preview + playback/open controls) and runs sandboxed form scripts.

### AFB-REQ7: FastHTML supports `<audio>` and safe inline/file `<svg>` via modular add-on capabilities

The portable subset (FastHTML) supports `<audio>` (and `<source>`, with `controls`, `preload`, `muted`, `loop`, `src`, `type`) so audio-review questions render without falling back to web-only, and admits a safe vector subset of SVG, inline `<svg>` and `<img>` whose source is an SVG file of the content directory or a `data:image/svg+xml` URL, rendered by an existing mature in-process SVG library. Audio, video and SVG are add-on modules of the FastHTML runtime: a client app compiles in only the ones it needs, and a client without one treats a form that uses it as it treats a non-portable form. Operator, 2026-12-18 (R98), verbatim: "The FastHTML runtime also needs to support audio. If it can support SVG with reasonable performance through existing mature libraries, this is on the table too" and "it can benefit from a modular implementation where audio, video and SVG are add-on modules that don't have to be compiled in all client apps". _Why:_ spoken notes, sound regressions and diagrams are often the shortest evidence for a decision, and a vector diagram stays sharp at every size and theme; keeping the media modular keeps small clients small. _Observed:_ `<audio>` and `<source>` with content-directory or `data:` sources, an inline `<svg>` diagram of the safe subset, and `<img src="diagram.svg">` pass `validatePortableForm`, while an external (`http:`, `https:`, `javascript:`) media source, `<script>`, `<foreignObject>`, animation elements, `<filter>`, an external `<image>` and any `on*` attribute inside `<svg>` each report a violation; the `notice-audio` and `inline-svg-diagram` fixtures validate as portable.

<a id="afb-req8-a-question-carries-free-form-tags-agents-change-at-any-time"></a>

### AFB-REQ8: A question carries free-form tags agents change at any time `[status:approved]`

A question carries free-form tags. Agents change them at any time, and the CLIs
expose them. The inbox search takes a tag name or a session name. The search half is
[WebUI-PRD.md → WINBOX-REQ4](WebUI-PRD.md#winbox-req4-the-inbox-is-searched-by-tag-or-session-and-next-and-back-walk-the-matches).
Operator, 2026-12-23, verbatim: "free-form tags associated with the questions. This
should be present both in the current old school fleet development question anwering
system and in the future agent harbor inbox. The tagging can be exposed through the
CLIs. The tags should be changable by the agents at any time. The search function
within agent harbor's inbox path and the question answering webui should allow a tag
name or a session name to be entered. Active search with matches then changes the set
of questions the user iterates through with the next/back buttons. When a particular
question is being displayed, the UI should show both its tags and the originating
session. Both indicators are clickable which then focuses/navigates the UI to the
equivalent of a search result for the particular session name or tag name ... and
yes, the search should allow entering a session name too". This page covers the Agent
Harbor half. The old-school fleet question-answering half (the fleet tooling and its
FastHTML questions app) is tracked there, not here. The design is
[§ Tags](#tags). _Why:_ an agent knows facts about its question that the operator
wants to sort and walk work by, and those facts change while the question waits.
_Observed:_ a question created with a tag is found by searching for that tag; an
agent's CLI call that changes the tags changes what an open inbox shows and finds,
without losing an unsent answer.

## Feedback types

There are **five types**. The first four are _structured_: the WebUI
renders standard controls and the response shape is fixed. The fifth,
`custom_form`, is _agent-authored_: the WebUI iframes the agent's HTML
and the response shape is whatever JSON the iframe posts back.

| Type           | Question UI                | Response shape                                  | Notes                                                                             |
| -------------- | -------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------- |
| `question`     | Multi-line text input      | `{ "text": string }`                            | Free-form text answer.                                                            |
| `options`      | Radio or checkbox list     | `{ "selectedOptions": string[] }`               | Multi-select. Single-select is just a list of length 1.                           |
| `confirmation` | Approve / Reject buttons   | `{ "confirmed": boolean }`                      | Yes/no.                                                                           |
| `information`  | "Acknowledge" button       | `{ "acknowledged": true }`                      | Agent surfaces a notice; no decision required.                                    |
| `custom_form`  | Agent-authored HTML iframe | Agent-defined JSON (server stores it verbatim). | Agent supplies an `index.html` in the content directory; iframe is the entire UI. |

Every structured type can OPTIONALLY include a content directory with
images, videos, and rich HTML attachments — those supplement the standard
controls. `custom_form` REQUIRES a content directory with at minimum an
`index.html`.

### Related options

☐ Approved 2026-11-27 by ZK (ah-manager-questions q2); built for the server, the WebUI and the
CLI, not yet for the TUI, chat or voice. The 2026-12-02 amendments (the headline, the option
limit, partial answers, the matrix rule, `show`): _Approved 2026-12-02 by ZK (ah-manager-questions q4)._
[milestones/2026-11-27-AH-Manager-Questions.milestones.org](../milestones/2026-11-27-AH-Manager-Questions.milestones.org)
MQ5. The operator: "how the manager prenents a tree or matrix of interconnected options. Our
own UI may be more sophisticated to what is currently being implemneted in the terminal agent
harnesses since we have the full power of HTML", and "we should not overly complicate the
system. We cannot afford to give very detailed instructions to the manager or the
implementation agents. The system may be complex behind the scenes, but the surface needs to
be simple."

An `options` request may ask up to four questions together, written the way an agent's own
question tool writes them: each question has a `header`, the `question` text, `multiSelect`
and its options, each option a `label` and a `description`. One optional field relates them:

- **`requires`** on an option: the choices it needs, as `"<header>: <label>"`, or a list of
  them when any one will do. The option can be chosen only when such a choice is made.

A request with `questions` needs no top-level `question`: its headline is the first
question's text. A question offers at most 26 options, so the CLI can letter them. A request
carries `options` or `questions`, not both.

```json
{
  "type": "options",
  "questions": [
    {
      "header": "Scope",
      "question": "Where does the retry budget apply?",
      "options": [
        { "label": "Per run", "description": "No spec change; …" },
        { "label": "Fleet-wide", "description": "Adds an FM-REQ; …" }
      ]
    },
    {
      "header": "Store",
      "question": "Where is the budget kept?",
      "options": [
        { "label": "In the RunSpec", "description": "…", "requires": "Scope: Per run" },
        { "label": "On the hub", "description": "…", "requires": "Scope: Fleet-wide" }
      ]
    }
  ]
}
```

Everything else happens behind that surface:

- **The server** reads the `requires` as constraints and refuses (`400`) a request in which
  some option can never be chosen, naming it. It checks each response against them and
  refuses one that breaks them, naming the requirement. A response answers at least one
  question and may leave the others unanswered. The response gives the chosen
  labels per header: `{ "answers": { "<header>": ["<label>", ...] } }`.
- **The WebUI** draws the questions as one decision:
  - An option whose requirement is not met looks unavailable (`aria-disabled`, still
    focusable) and shows its reason ("needs _Scope: Fleet-wide_") with a **Choose Scope:
    Fleet-wide** link that makes that choice; choosing the option itself does nothing until
    then.
  - A choice whose requirement stops holding, because an earlier choice changed, is cleared,
    and its question shows "Cleared: needs _Scope: Per run_" with **Undo** until the next
    change. Submit stays available: the server checks the response anyway.
  - A question none of whose options is available yet is shown once an earlier choice opens
    it, one level deep.
  - Two questions in which every option of the second requires options of the first are
    drawn as a matrix, rows by columns, with the cells that cannot be chosen greyed out. Each
    cell is one choice of both answers, named "<row label> × <column label>". Arrow keys move
    between cells and skip the ones that cannot be chosen. The matrix is drawn only when it
    fits the form's width; otherwise, and always below 600 px, the two questions are asked in
    order. The matrix is used only for two single-select questions, and a question is part
    of at most one matrix.
  - Revealed questions follow `ui.motion` and `ui.motionSpeed`, and the form's height
    changes use the shared size-change helper
    ([Design-System.md → Motion](Design-System/Design-System.md#motion)).
  - Each option's description (its implications) and its links show beside it. A
    workspace path opens in the files sidebar
    ([WebUI-Terminal-Links.md → TLINK-REQ3](WebUI-Terminal-Links.md)). A description is not
    session activity, so the server sends no link spans for it: the WebUI resolves its paths
    with the terminal's resolver and draws them with the activity feed's link renderer. This is
    the one place the WebUI finds paths in text itself
    ([Clickable-Identifiers.md → CLK-REQ9](Clickable-Identifiers.md)).
- **The CLI, the TUI, chat channels and voice** ask the questions in order as numbered
  questions with lettered options. An option's requirement is read as part of its
  description, and a question with no option available is skipped. `ah feedback show`,
  which asks nothing, lists every question with its requirements.
- **Why this shape.** Prior art informed it without settling it.
  - The terminal agents' question tools ask flat, independent questions: Claude Code's
    `AskUserQuestion` asks 1–4 questions of 2–4 options
    (<https://code.claude.com/docs/en/agent-sdk/user-input>), and Gemini CLI's `ask_user`
    (<https://geminicli.com/docs/tools/ask-user/>) and Codex's `request_user_input`
    (<https://raw.githubusercontent.com/openai/codex/main/codex-rs/protocol/src/request_user_input.rs>)
    are alike. So `requires` is the one addition an agent learns.
  - "Requires" is the cross-tree constraint of feature models
    (<https://en.wikipedia.org/wiki/Feature_model>). A disabled option is explained by the
    user's own choices, as product configurators explain it
    (<https://research.ucc.ie/en/publications/explanation-in-product-configuration/>).
  - The matrix is a two-dimension morphological box with its inconsistent cells removed
    (<https://www.swemorph.com/ma.html>).
  - Mark unavailable with a reason rather than hide
    (<https://smart-interface-design-patterns.com/articles/hidden-vs-disabled/>), and reveal
    follow-up questions one level deep (<https://www.nngroup.com/articles/progressive-disclosure/>,
    <https://design-system.service.gov.uk/components/radios/>).
- _Observed by:_ server tests of the impossible-option refusal and the response check;
  component tests and Pages/TaskDetails stories, over stand-ins with no network, of a
  two-question tree, a matrix with cells that cannot be chosen, an invalidated choice with
  Undo, the phone-width fallback and a reframed question with links and citations; a CLI test
  of the numbered form.

## Rich media attachments (for structured types)

Structured types can attach media to the **question itself** and to
**individual options**. Each attachment is rendered inline by the WebUI
according to its `type`:

| Attachment type | Rendered as                                  | Used for                                                  |
| --------------- | -------------------------------------------- | --------------------------------------------------------- |
| `image`         | `<img>` (PNG, SVG, JPEG, WebP)               | Screenshots, mockups, charts, diagrams.                   |
| `video`         | `<video controls>` (MP4, WebM)               | Screen recordings, demos.                                 |
| `url`           | Sandboxed `<iframe sandbox="allow-scripts">` | Live preview deployments, agent-hosted pages, dashboards. |

### Attachment data model

```typescript
interface MediaAttachment {
  /** Stable identifier annotations use to name this attachment (see
   *  "Annotations"). Unique across the whole request, including the
   *  attachments of every option. Optional; an attachment without an id is
   *  addressed by its `src`. */
  id?: string;

  type: 'image' | 'video' | 'url';

  /** For `image` and `video`: a path relative to the feedback content
   *  directory (e.g. `assets/sidebar.png`). The WebUI resolves it
   *  through `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}`.
   *  For `url`: an absolute URL (https://) or a relative path resolved
   *  the same way (e.g. `previews/sidebar/`). External absolute URLs
   *  are loaded directly by the iframe; relative paths are served by
   *  the REST API. */
  src: string;

  /** Preferred display width in CSS pixels. Drives the WebUI's
   *  side-by-side vs carousel layout decision (see below). */
  width?: number;

  /** Preferred display height in CSS pixels. */
  height?: number;

  /** Optional caption displayed below the media. Plain text; no HTML. */
  caption?: string;

  /** On a mockup derived from a captured screen of an existing product: the
   *  capture it was built from (see "Captured screens"). Only an `image` or
   *  `url` attachment may carry one, and never naming itself. */
  sourceCapture?: SourceCapture;

  /** Marks a mockup derived from the user's own product, inseparably from
   *  the disclaimer every surface shows with it (see "Derived mockups").
   *  Implied by `sourceCapture`. */
  derived?: DerivedMockup;
}

/** The derived-mockup marker. There is no spelling of it without its
 *  disclaimer, and the disclaimer has exactly one allowed text. */
interface DerivedMockup {
  disclaimer: 'This is a visual mockup, not a rendering of your actual product. Differences from your real screens are artifacts of the mockup, not proposed changes.';
}

/** A captured screen, as the capture manifest names it. */
interface SourceCapture {
  /** The screen's id in `data/captures.json`. */
  screen: string;
  /** The capture image: a content-directory path (no `..`, not absolute, not
   *  a URL), e.g. `assets/captures/settings.png`. */
  src: string;
}
```

### Viewport behaviour

The WebUI displays attachments side-by-side when they fit within the
available width, and switches to a horizontal carousel with prev/next
controls otherwise. Sizing hints (`width` / `height`) make the choice
deterministic. Two 600 px wide screenshots show side-by-side on a desktop;
a single 1200 px panoramic mockup forces the carousel.

### Derived mockups

A mockup derived from the user's own product looks almost right, so every
place it approximates reads as a defect or as a redesign nobody asked for, and
the feedback the user gives is about the wrong thing
([Design-First-Product-Development.md](Design-First-Product-Development.md)
§ "The disclaimer is mandatory"). Such an attachment is therefore **marked
derived**, and the disclaimer is part of the attachment rather than a habit of
whoever wrote the request:

```json
{
  "id": "mockup-settings",
  "type": "image",
  "src": "assets/mockup-settings.png",
  "derived": {
    "disclaimer": "This is a visual mockup, not a rendering of your actual product. Differences from your real screens are artifacts of the mockup, not proposed changes."
  }
}
```

**One field pair on the wire.** The marker is `derived`, and its only content
is the disclaimer. The text is fixed by the contract
(`DERIVED_MOCKUP_DISCLAIMER` in `crates/ah-rest-api-contract` and in
`@agent-harbor/rest-client`; the OpenAPI schema `MockupDisclaimer` allows that
one value), so every derived mockup states both halves — that it is a mockup
rather than a rendering of the real product, and that differences are mockup
artifacts rather than proposed changes. The marker cannot be written without
the disclaimer, and a payload with one but not the other does not deserialize:
`"derived": true`, `"derived": {}`, an empty or reworded disclaimer, a field
beside it, and a `disclaimer` outside `derived` are all refused.

**`sourceCapture` implies it.** An attachment that names the capture it was
built from (see "Captured screens") is derived by definition. The server reads
and writes such an attachment with the marker whether or not the agent set it,
and every renderer treats it as derived too, so an agent that names the
capture and forgets the marker is still covered. A derived mockup built from
something other than a capture — a screenshot the user supplied, the agent's
knowledge of the product — must set `derived` itself.

**Refused at creation.** `POST .../feedback` rejects a request whose
attachment, its own or an option's, carries the marker without its exact
disclaimer (a `422` naming the disclaimer, from the request body's
deserialization), and stores nothing.

**Refused at render.** Every surface presents attachments through the shared
viewmodel (`webui/shared/src/viewmodel/mockup-disclaimer-vm.ts`), which
re-checks the marker independently of the server: a derived attachment is
handed to a renderer only together with its disclaimer, in a frozen
presentation, and one whose marker lost its disclaimer is refused — the
surface shows the refusal in place of the request, never the mockup bare.

**Shown on every surface.**

- _WebUI and the Agent Harbor app_ — a note (`role="note"`) in the mockup's
  own figure, above the mockup, stating both halves.
- _Editor extensions_ — the VS Code sidebar's feedback banner states both
  halves under the question of a request that shows a derived mockup.
- _Tray_ — the tray cannot show the mockup, but it is what the user glances at
  first: the feed (`GET /api/v1/feedback-deliveries`) lists such a request with
  `derived`, and the tray marks its menu row `[Mockup]` with both halves on the
  rows beneath it, and puts the disclaimer in the notification, right after
  the question. A feed whose marker arrived without its disclaimer is refused.
- _Third-party channels_ — the announcement or message carries the disclaimer
  under the question.

Agents are told to mark derived mockups (the Design-First skill); the
enforcement above does not depend on their doing so.

## Annotations

"This isn't quite right" is not actionable; a region plus two words usually is.
A response may therefore carry **annotations**: marks the user drew on an
attachment, and comments anchored to a location on it. They exist so that the
remark and its subject arrive together, and so that the agent never has to
guess which part of a design the user meant
([Design-First-Product-Development.md](Design-First-Product-Development.md)
§ "Collecting the answer").

Annotations are **structured data an agent enumerates**, never a composited
image. A returned bitmap of scribbles would hand the agent a picture it must
interpret, which is the ambiguity annotations exist to remove; the contract has
no representation for one and the server refuses anything that is not one of
the mark kinds below.

### Data model

```typescript
/** A point in the attachment's own coordinate space (see below). */
interface AnnotationPoint {
  x: number; // fraction of the attachment width,  0 = left edge, 1 = right edge
  y: number; // fraction of the attachment height, 0 = top edge,  1 = bottom edge
}

type AnnotationMark =
  | { kind: 'pin'; at: AnnotationPoint } // the minimal anchor for a comment
  | { kind: 'freehand'; points: AnnotationPoint[] } // stroke, in drawing order (2..4096 points)
  | { kind: 'rectangle'; from: AnnotationPoint; to: AnnotationPoint } // opposite corners
  | { kind: 'ellipse'; from: AnnotationPoint; to: AnnotationPoint } // bounding-box corners
  | { kind: 'arrow'; from: AnnotationPoint; to: AnnotationPoint } // tail -> head
  | { kind: 'strikethrough'; from: AnnotationPoint; to: AnnotationPoint }; // strike line

interface FeedbackAnnotation {
  /** The annotated attachment: its `id`, or its `src` when it has no id. */
  attachmentId: string;
  /** The mark's geometry. */
  mark: AnnotationMark;
  /** Optional remark anchored to the mark (at most 4000 characters). */
  comment?: string;
  /** The option that owns the annotated attachment. Resolved by the server
   *  when the response is recorded; see "Variant comparison". */
  optionId?: string;
  /** The captured screen the annotated mockup derives from: the attachment's
   *  `sourceCapture`, resolved by the server the same way (see "Captured
   *  screens"). */
  sourceCapture?: SourceCapture;
}
```

The **anchor** of an annotation is its `attachmentId` plus its `mark`. An
**anchored comment** is an annotation whose `comment` is set. A comment may be
anchored to any mark; `pin` is the mark for a comment about a point. The single
location a remark refers to is the pin's point, the arrow's head, or the centre
of the bounding box of any other mark.

Images (`image`) and rendered HTML (`url`) are annotatable. Videos are not: a
mark on a video has no frame to refer to.

### Where annotations travel

Annotations ride in the response payload under the reserved key
`annotations`, beside the type-specific fields:

```json
{ "selectedOptions": ["b"], "annotations": [FeedbackAnnotation, ...] }
```

The key is reserved in **every** response shape, `custom_form` included (a
`custom_form` payload that carries annotations must be a JSON object). Keeping
them inside the payload means everything that already carries a response —
`GET /feedback/{fid}`, the `feedback_responded` event, the durable delivery of
the answer into the asking session, and the audit trail — carries the
annotations without a second channel.

When `POST .../respond` receives a payload with annotations, the server:

1. validates every annotation's shape and that every coordinate lies in
   `[0, 1]`;
2. resolves every `attachmentId` against the request being answered. It must
   name exactly one annotatable attachment of the request or of one of its
   options. An unknown target, an ambiguous one (two attachments without ids
   sharing a `src`), or a video is refused with `400`;
3. sets `optionId` on every annotation to the option that owns its attachment
   (absent for the request's own attachments). A client-supplied `optionId`
   that disagrees with the owner is refused with `400`, not corrected, because
   it means the client attributed the mark to a candidate it was not drawn on.
   It sets `sourceCapture` the same way, from the attachment's own
   `sourceCapture` (absent when the attachment derives from no capture), and
   refuses a client-supplied one that disagrees;
4. records and delivers the payload with the resolved annotations.

Request creation refuses attachment ids that are empty or duplicated anywhere
in the request, since an id that names two attachments could attribute a mark
on one candidate to another.

### Coordinate contract

Annotation coordinates are expressed in the **attachment's own coordinate
space**: fractions of the attachment's extent, `(0, 0)` at its top-left corner
and `(1, 1)` at its bottom-right. They are never display pixels. § "Viewport
behaviour" makes the width an attachment is shown at depend on the viewer's
display, so the same spot is a different display-pixel position on a laptop, a
phone and an editor panel. A fraction of the attachment is the same on all of
them.

- **Extent.** For an `image`, the extent is the image itself: a renderer
  measures a pointer against the box the image is drawn in, and the image fills
  that box. For rendered HTML (`url`), the extent is the reference frame given
  by the attachment's `width` x `height` hints, each missing hint falling back
  to a default reference frame of 1280 x 800 CSS pixels. A renderer that lets
  a user annotate HTML MUST lay the page out at that reference size and scale
  the result, so that layout reflow cannot move content under a mark. An agent
  that cares about the page's aspect SHOULD therefore declare `width` and
  `height`. `FeedbackAttachment::annotation_reference_size` (Rust) and
  `annotationReferenceSize` (TypeScript) compute the frame.
- **Resolving to pixels.** A point resolves to pixels of any box of
  `W` x `H` as `(x * W, y * H)`: to natural image pixels with the image's
  natural size, to the attachment's declared size with its `width`/`height`
  hints, and to the screen with the displayed size.
- **Quantization.** Producers quantize every coordinate onto a grid of 2^-20
  (`round(v * 2^20) / 2^20`) after clamping it into `[0, 1]`. Because the grid
  is a power of two, `point -> pixels -> point` is exact in IEEE double
  precision at every size, so a mark never drifts however often the attachment
  is re-rendered, and the same spot marked at two display widths stores
  bit-for-bit identically. The grid is finer than one pixel for any attachment
  narrower than 2^20 pixels, so rounding a resolved position to the nearest
  integer recovers the pixel that was marked. Consumers MUST accept any finite
  value in `[0, 1]`, quantized or not.
- **Out of range.** A pointer dragged past the attachment's edge is clamped
  onto the edge by the producer. A value outside `[0, 1]` on the wire, or a
  non-finite one, is refused.

The reference implementations are `AnnotationPoint::from_pixels` /
`to_pixels` in `crates/ah-rest-api-contract/src/types.rs` and
`displayToNormalized` / `normalizedToPixels` in
`webui/shared/src/viewmodel/feedback-annotation-vm.ts`.

### Variant comparison

The common visual question is several candidate designs rather than one. A
variant comparison is an `options` request whose options are the candidates,
each carrying its own attachments (with distinct `id`s). The user annotates each
candidate independently and expresses one preference through the usual
`selectedOptions`. Because the server resolves `optionId` on every annotation,
the agent groups marks by candidate directly:

```json
{
  "selectedOptions": ["b"],
  "annotations": [
    {
      "attachmentId": "layout-b",
      "optionId": "b",
      "mark": { "kind": "rectangle", "from": { "x": 0.1, "y": 0.1 }, "to": { "x": 0.4, "y": 0.3 } },
      "comment": "Sidebar too wide"
    },
    {
      "attachmentId": "layout-c",
      "optionId": "c",
      "mark": {
        "kind": "strikethrough",
        "from": { "x": 0.2, "y": 0.5 },
        "to": { "x": 0.8, "y": 0.5 }
      },
      "comment": "Never this chart"
    }
  ]
}
```

### Producing annotations

- The WebUI renders an annotation surface over every annotatable attachment
  of a pending request, the request's own and each option's (freehand,
  rectangle, strikethrough and pin tools, plus a comment field per mark), and
  merges what the user drew into the response it submits. An `image` is drawn
  at its displayed size. A `url` is rendered in a sandboxed iframe
  (`sandbox="allow-scripts"`, as for `custom_form`) laid out at its reference
  frame and scaled to the available width; the surface over it takes the
  pointer, and a link beside it opens the page for interactive use.
- Agent-authored HTML (`custom_form`, or a `url` preview it hosts) may
  implement its own marking UI and return annotations through the
  `ah.feedback.submit` message (see "Iframe → parent messages").

Both paths go through one shared implementation in `webui/shared`, so the
WebUI and the editor extensions handle annotated responses identically.

## WebUI presentation

☐ Proposed (operator, 2026-11-19). The WebUI shows open requests as
**questions** at the top of the session's central column
([WebUI-Task-Details-Page.md → TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)).
The point of the content directory is that "the agent working on a particular
session can design something very custom when presenting the user with an
input request. It can for example, plot some data, ask the user to choose
between several visual designs, etc." (operator, 2026-11-19). The WebUI must
make such content comfortable to inspect:

- **Full screen.** Every presented item opens full screen: each image, video
  and `url` attachment of the question or of an option, and the `custom_form`
  iframe itself. The full-screen view keeps working in the item: a
  `custom_form` stays interactive and posts its response from full screen,
  and annotations ([Annotations](#annotations)) can be drawn there.
- **Moving between items.** In full screen, `←` and `→` (and on-screen
  arrows) move through the request's items in order, with the item's caption
  and, for an option's attachment, the option's label. `Escape` closes and
  returns focus to the item that opened it.
- **Comparing variants.** For a [variant comparison](#variant-comparison),
  full screen also offers a side-by-side mode of two or three candidates at
  equal scale (default; operator may revise). The candidate can be chosen
  from full screen, which sets `selectedOptions` exactly as the form does.
- **Sizing.** Content is laid out at its reference viewport
  ([Viewport behaviour](#viewport-behaviour)) and scaled to fit, with a 1:1
  toggle. Nothing presented is cropped without a way to see the rest.
- **Security unchanged.** Full screen uses the same sandbox, CSP and
  `postMessage` origin checks as the inline view
  ([Security and abuse](#security-and-abuse)).
- _Observed by:_ component tests of the keys and of choosing a candidate in
  full screen; stories whose stand-ins serve an interactive plot form, a
  three-design comparison, and video and HTML attachments.

## Options

```typescript
interface FeedbackOption {
  /** Stable identifier the agent uses to recognize the choice. */
  id: string;
  /** Short label rendered next to the radio / checkbox. Markdown. */
  label: string;
  /** Optional longer description rendered below the label. Markdown. */
  description?: string;
  /** Optional media attached to this option. Side-by-side with other
   *  option attachments. */
  attachments?: MediaAttachment[];
}
```

## Content directory

A feedback request that involves more than a one-line question is backed
by a content directory at:

```
.ah/feedback/{taskId}/{feedbackId}/
├── index.html              # Required for `custom_form`; optional otherwise.
├── assets/                 # Images, videos, fonts, CSS, JS. Referenced by relative path from index.html or from attachments.
│   ├── sidebar.png
│   ├── topnav.png
│   ├── comparison.svg
│   └── demo.mp4
├── previews/               # Live preview builds (static HTML/JS). Each subdir can be loaded as a `url` attachment with `src: "previews/sidebar/"`.
│   ├── sidebar/
│   └── topnav/
└── data/                   # Supporting data files (CSV, JSON) that the page or attachments load via fetch().
    └── benchmark.json
```

The structure is **convention, not enforcement** — the server cares only
that paths are well-formed and stay inside the feedback directory.
`assets/` / `previews/` / `data/` are recommended subdirectories for legibility.

### Captured screens

When the task is to change an existing product, the screens of the real product
are the source material for its mockups, and they live in the content directory
like any other attachable file. A capture pass
(`ah desktop capture-pass`, [Computer-Use/Skills/Desktop-Automation.md](Computer-Use/Skills/Desktop-Automation.md)
§ "Gathering visual source material") writes them in this layout:

```
.ah/feedback/{taskId}/{feedbackId}/
├── assets/captures/        # One PNG per distinct screen: {screen}.png
│   ├── agent-harbor-test-fixture.png
│   └── fixture-settings.png
└── data/captures.json      # The capture manifest
```

The manifest (`schema: "ah.desktop.capture-pass/v1"`) lists every screen once,
in the order first reached, with:

- `id` — the screen's id: the window title (or the name the plan declared),
  reduced to a file-name-safe slug;
- `title` — the focused window's title when the screen was reached;
- `src`, `width`, `height`, `sha256` — the capture, as a content-directory path;
- `routes` — **every** route that reached the screen, each a name plus the
  input steps taken from the start screen. A screen reached two ways records
  both;
- `attachment` — the capture as a `MediaAttachment` (`id: "capture-{screen}"`),
  usable on a request as it stands;
- `sourceCapture` — the `{ screen, src }` pair a mockup derived from this screen
  carries. Naming it makes the mockup derived (see "Derived mockups"): it is
  shown with the mockup disclaimer on every surface.

**Provenance.** A mockup built from a capture names it in its attachment's
`sourceCapture`. Request creation validates the pair (`400` for an empty screen,
a `src` that is not a content-directory path, a `sourceCapture` on a video, or an
attachment naming itself), and the server copies it onto every annotation of
that attachment when a response is recorded (see "Where annotations travel"), so
an agent relates each mark to the real screen — and, through the manifest, to
the route that opens it — without joining tables. Because annotation coordinates
are fractions of the attachment (see "Coordinate contract"), a mark on a mockup
resolves onto the capture's own pixels whatever size the mockup was drawn at.

A capture pass never stores a frame it cannot vouch for: a display that cannot
be captured fails the pass with the reason named, and a frame that decodes to a
single color (or is fully transparent) is rejected rather than written. A
failed pass leaves no capture and no manifest behind, and leaves an earlier
pass in the same directory as it was.

### Two ways to populate the directory

**Filesystem-direct (local executor).** When the agent runs on a machine
that shares the daemon's filesystem (typical of `taskExecutor: "native"`
in local mode), the agent writes files directly to the on-disk path. The
server reads them when the WebUI requests them. No upload step.

**REST upload (remote executor).** When the agent runs on a different
host (the typical hosted-platform setup), the agent uploads files via
REST: `PUT /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}`.
The server writes them to the on-disk path and serves them the same way.

**Where the server keeps content.** For a local session the content root is
the task workspace's `.ah/feedback/{taskId}/{feedbackId}/`. When the asking
session (`sessionId`) runs on another executor, or the task has no workspace
on the server, that path means nothing on the server, so uploads go to a
server-held store instead (beside the server's database), and a file the
agent wrote filesystem-direct in its own workspace on the executor is served
by reading it through the executor (`ReadSessionFile`), with the server's own
content type and CSP. Either way the request's content is reachable from the
user's surface without the agent knowing where it runs
([Communication-Channels.md §Remote sessions](Communication-Channels.md#remote-sessions)).

The TaskOrchestrationSDK (and AgentHarborSDK) hides the distinction — callers always pass a local
path or an inline string; the SDK uploads if needed.

## Referenced files

_Serves: AFB-REQ1, AFB-REQ2, AFB-REQ3._ ☐ Proposed, not built.

A request's content directory holds a snapshot of every file its page mentions, and
the request lists them, so a surface can show them in a sidebar beside the form:

```
.ah/feedback/{taskId}/{feedbackId}/
├── index.html              # mentions rewritten as links into files/
├── files/                  # one snapshot per referenced file or diff
│   ├── ah-recorder--src--link_resolver.rs
│   ├── 3f2a9c1e04b7--specs--Agent-Feedback.md
│   └── diff-3f2a9c1e04b7.diff
└── …
```

**The list.** A request carries `referencedFiles` (on the wire, §1 of the wire
contract), and the content directory's manifest `request.json` carries the same list
as `referenced_files`, so a client that reads the directory alone (a terminal client,
the fleet's file-based question tooling) needs no server call. Each entry:

| Field       | Meaning                                                                                                          |
| ----------- | ---------------------------------------------------------------------------------------------------------------- |
| `id`        | the entry's id within the request (`f1`, `f2`, …)                                                                |
| `label`     | the name to show: the workspace-relative path, or the path as cited                                              |
| `origin`    | where the snapshot was taken: `<host>:<path>`, `<host>:<repo>@<rev>:<path>`, or `<host>:<repo>@<rev>` for a diff |
| `rev`       | the revision, for a file read at a commit or a diff (optional)                                                   |
| `lines`     | `[start, end]`, the cited lines (optional; one line is `[n, n]`)                                                 |
| `kind`      | `file` or `diff`                                                                                                 |
| `src`       | the snapshot, `files/<slug>`, relative to the content directory                                                  |
| `size`      | the size of the original in bytes                                                                                |
| `truncated` | `true` when the snapshot holds only the first part of a larger file (optional)                                   |

A file cited several times is snapshotted once; each distinct line range is its own
entry pointing at the same `src`. A snapshot is the file as it was when the request
was created (or revised), not a live link: the person decides on what the agent saw.

**Recognizing mentions.** The executor that creates the request recognizes mentions
with the file-index source of the identifier registry
([Clickable-Identifiers.md § Registry sources](Clickable-Identifiers.md#registry-sources);
`WorkspaceIndex`, `scan_path_tokens` and `resolve_token` in
`crates/ah-recorder/src/link_resolver.rs`): the index of the whole workspace,
`basename -> [workspace-relative paths]`, honoring the VCS and Agent Harbor ignore rules
(`.git`, `target`, `node_modules`, build caches, dotfiles), already built per
`(session, snapshot)` for the session viewers. It does not build a second index.

- **Where it looks.** Every visible text node of the page: prose, quoted strings
  (single, double, backtick), parenthesized paths and `code`/`pre`. It skips text that
  is already a link (`a`), the document head, `style`, `script` and form controls
  (`textarea`, `select`/`option`, `button`), and attributes.
- **What is a token.** Whitespace-separated words (and quoted spans that hold a space)
  with surrounding quotes, brackets and sentence punctuation trimmed, and a location
  suffix split off: `:line`, `:line:col`, `:start-end`, `(line)`, `#Lline`,
  `#Lstart-Lend`. URL schemes, flags (`--foo`) and words with neither a `/` nor an
  extension holding a letter are never looked up, as in session output.
- **Resolution.** Filename-first lookup of the token's basename, then the prefix
  filter (a candidate must end with the cited `…/dir/name`), ranked cwd-first, then
  paths the session modified, then shortest path, then lexicographic. A full citation
  (absolute, `./`, `../`, `~/`, or a workspace-relative path under an ignored
  directory) is checked with one `stat`. Zero candidates leave the text inert; several
  package the first-ranked and the create call reports the token as ambiguous with the
  number of candidates.
- **Other spellings.** `file://<path>`; a path on another host,
  `sshfs://<host>/<path>[:line]` and `<host>:<path>`, read through that host's
  executor; `<repo>@<rev>:<path>`, read with `git show <rev>:<path>`, and a bare
  `<repo>@<rev>` followed in the same block by a path, which reads that path at the
  revision. A repository is a workspace root or a repository directly inside one.
- **Explicit attachments.** The create call (and the SDK wrappers) take
  `attachFiles` (paths, each with an optional range) and `attachDiffs` (revisions,
  `git show <rev>`), packaged whether or not the page mentions them. An explicit
  attachment that cannot be packaged fails the create call; a mention that cannot is
  reported and left inert.

**Safety.** Packaging never reads a file the denylist matches, and checks it before
any byte is read, on whichever host the file lives:

- names `.env*`, `*.age`, `*secret*`, `*token*`, `*key*`, `*.pem`, `*.p12`,
  `*credentials*`; directories `*secret*`, `*credentials*`, `.ssh`; anything under the
  user's `~/.ssh/` or `~/.config/`;
- a diff omits the denylisted paths it touches (each reported), rather than carrying
  their changes;
- a file with a NUL byte in its first 8 KiB is binary and skipped;
- a snapshot is capped at 512 KiB (the rest cut at a line boundary, `truncated: true`)
  and a request's snapshots at 5 MiB, inside the content caps of
  [Security and abuse](#security-and-abuse); a file past the total cap is skipped.

The create call returns what it packaged and, for every mention it did not package,
why (`blocked`, `binary`, `cap`, `not found`, `ambiguous`), so the agent can fix the
page before the person sees it.

**Links in the page.** Each packaged mention is wrapped in place as
`<a class="ah-file-ref" href="files/<slug>">…</a>`, with `#L<start>-L<end>` (or
`#L<n>`) when lines were cited. The link is inside the portable subset (an `a` with
`class` and an `href` into the content directory), so rewriting never makes a portable
form non-portable. A surface opens an `ah-file-ref` link in its sidebar, scrolled to
and highlighting the cited lines, instead of navigating the form away; the sidebar also
lists the entries no mention links to (explicit attachments, diffs).

**Across hosts.** When the asking session runs on another executor, the executor
packages the files where they are, before the content is uploaded
([Two ways to populate the directory](#two-ways-to-populate-the-directory)), so the
server never reaches into the executor's workspace for them. The upload publishes
the request only when the whole directory, `files/` included, is in place: a surface
never shows a request whose snapshots are partly missing.

_Observed by:_ a request created from a page citing a bare file name, a quoted path, a
partial suffix with a range, a path on another host and a commit lists each in
`referencedFiles` with its snapshot; English prose, flags, URLs and missing names
package nothing; a denylisted file, a binary file and a file over the cap are blocked,
skipped and truncated as above; the rewritten page validates as portable; clicking a
mention in the WebUI opens the sidebar at the cited lines.

## Iframe rendering and the `postMessage` protocol

The WebUI renders every feedback content directory inside a **sandboxed
iframe** with `sandbox="allow-scripts"`. The iframe:

- has no access to parent-frame DOM, cookies, or localStorage;
- cannot navigate the top window;
- cannot open popups;
- cannot submit forms to arbitrary origins (the spec disallows
  `allow-forms`);
- runs JavaScript and can `fetch()` resources from its own origin
  (subject to CSP — see below);
- communicates with the parent **only** via `window.postMessage`.

The agent's HTML therefore cannot, in practice, exfiltrate user
credentials or impersonate the user — even if the agent itself is
compromised. The parent (WebUI) brokers every interaction with the API.

The iframe runs the agent's scripts, so a message from it shows which frame
sent it, never that a person acted. A response is therefore committed only
in the parent: an `ah.feedback.submit` is a proposal, which the parent renders
in a commit control outside the iframe, where the agent's page cannot draw
or script (the request's title, the proposed answer in the form of the
request's `type`, and a Commit button). Only the user's action on that control
posts the response, and it posts exactly the proposal the control showed; a
later proposal from the iframe replaces the one on display and needs its own
commit. A proposal the user does not commit is never sent.

### CSP applied to served content

Every response from `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/*`
includes:

```
Content-Security-Policy:
  default-src 'self' 'unsafe-inline' data: blob: https:;
  connect-src 'self';
  frame-src 'self' https:;
  form-action 'none';
  base-uri 'none';
```

This lets the page load inline images, fonts, and SVG, fetch only from
its own origin, embed nested iframes from any HTTPS origin (live
previews), and explicitly **forbid** HTML form submissions — the only
escape hatch is `postMessage`.

### Message envelope

Messages between the iframe and the parent share a common envelope:

```typescript
interface AhFeedbackEnvelope {
  /** All messages carry the protocol tag so the parent can ignore
   *  unrelated postMessage chatter. */
  protocol: 'ah.feedback.v1';
  /** Message kind — see below. */
  type: string;
  /** The feedback id this message pertains to. The parent verifies it
   *  matches the iframe it is currently hosting. */
  feedbackId: string;
  /** Type-specific payload. */
  payload?: unknown;
}
```

### Iframe → parent messages

| `type`               | Payload                                                     | Meaning                                                                                                                                                                                                                                                                                                                                                      |
| -------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah.feedback.ready`  | `{ }`                                                       | The page has finished loading and is ready to receive `init`.                                                                                                                                                                                                                                                                                                |
| `ah.feedback.resize` | `{ width?: number, height?: number }`                       | Request a new viewport size. The parent may honour or cap it.                                                                                                                                                                                                                                                                                                |
| `ah.feedback.submit` | `{ response: unknown, annotations?: FeedbackAnnotation[] }` | The iframe proposes a response. It is not an answer: the parent shows the proposal in its own commit control (below) and posts it to `POST /api/v1/tasks/{taskId}/feedback/{feedbackId}/respond`, with `response` as the body, only when the user commits it there. `annotations`, when present, are merged into `response.annotations` (see "Annotations"). |
| `ah.feedback.cancel` | `{ }`                                                       | The user cancelled. The parent closes the iframe without submitting. (The feedback request stays `pending`; the user can re-open it later.)                                                                                                                                                                                                                  |
| `ah.feedback.log`    | `{ level: "info"\|"warn"\|"error", message: string }`       | For agent diagnostics. The parent may surface in a dev console.                                                                                                                                                                                                                                                                                              |

An `ah.feedback.submit` whose `annotations` is present but malformed — not an
array, an unknown mark kind, a coordinate outside `[0, 1]` — is dropped like any
other invalid message, rather than forwarded without its annotations: silently
losing the marks would deliver the remark without its subject. The parent
merges the iframe's annotations after any `response.annotations` the page put
there itself and after those the user drew on the parent's own attachments,
and submits once. This logic lives in the shared `feedback-postmessage` module
in `webui/shared`, which every renderer of the contract uses.

The helper library exposes it as `AhFeedback.submit(response, annotations?)`.

### Parent → iframe messages

| `type`              | Payload                                                                              | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah.feedback.init`  | `{ taskId, feedbackId, locale, theme: "dark" \| "light", themeId?, tokens?, font? }` | Sent immediately after the iframe posts `ready` (once the WebUI's font is read). Carries the context the page needs to render. `theme` is the WebUI theme's base, dark or light, as before. `themeId` (optional) is the theme's id (`dark`, `light`, `fjord`, `daylight`, …; [Themes.md](Design-System/Themes.md)). `tokens` (optional) maps the kit's `--ah-*` tokens to their values resolved in that theme (CSS colours, e.g. `{ "--ah-page": "#353c4a", "--ah-brand": "#88c0d0" }`); the kit sets them on its root, so the page matches every theme, not only the two bases. A page or kit that ignores `themeId` and `tokens` keeps working from `theme`. `font` is `{ family, weight, data: ArrayBuffer }`, the WebUI's sans face, which the page's opaque origin cannot fetch itself; the kit adds it. `font` is optional: the WebUI sends `init` without it when it cannot read the font, and an older WebUI never sends it (nor `themeId` or `tokens`); the kit then keeps its fallback sans and its own dark/light tokens. |
| `ah.feedback.theme` | `{ theme, themeId?, tokens? }`                                                       | ✓ Implemented (UIK-M2, [Design-System/UI-Kit.md](Design-System/UI-Kit.md#how-the-tokens-arrive)): the theme part of `init`, sent again whenever the WebUI's theme changes while the form is open. The kit applies it as it applies `init`'s, replacing the previous theme's tokens, and then runs the page's `AhFeedback.onTheme` handlers; a page that ignores it keeps the theme it opened with.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `ah.feedback.echo`  | `{ message: string }`                                                                | Optional debug hook for round-trip testing.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

### Helper library

The server exposes a tiny client helper at:

```
GET /api/v1/feedback-client.js
```

Roughly 60 lines of JavaScript. Loadable from any feedback content page:

```html
<script src="/api/v1/feedback-client.js"></script>
<script>
  AhFeedback.onInit(ctx => {
    // ctx.theme: "dark" | "light"; ctx.themeId: "fjord", ...; the kit has
    // already applied ctx.tokens (--ah-*) to <html>.
    document.body.dataset.theme = ctx.theme;
  });

  document.getElementById('submit').addEventListener('click', () => {
    AhFeedback.submit({
      memoryBudgetMb: parseInt(document.getElementById('mem').value, 10),
      reviewer: document.getElementById('reviewer').value,
    });
  });

  // Request a taller viewport once the content is laid out.
  AhFeedback.resize({ height: document.body.scrollHeight });
</script>
```

The helper handles protocol versioning, message correlation, and the
`ah.feedback.ready` handshake. Agents that prefer not to depend on it
can hand-write `postMessage` calls — the envelope is fully specified
above.

### The feedback kit: a stylesheet and declarative helpers

☐ Proposed (operator, 2026-11-19: "For the feedback forms, do you think we
can come up with some standard library or a stylesheet that will simplify the
work of the agent when authoring a custom form? The downside here is that the
form creating agent must learn how to use our tooling.").

Next to the helper, the server serves a **kit** that makes a well-designed
form the short path, without hiding plain HTML:

✓ Implemented (UIK-M2, 2026-12-17): the kit is the Question Kit layer of the shared UI kit,
[Design-System/UI-Kit.md](Design-System/UI-Kit.md), which defines its tokens,
controls and classes once for question forms and extension pages; this
section keeps what is particular to a form. `feedback-kit.css` is the
foundation's document build followed by the question layer
(`assets/feedback-kit/question-layer.css`), and `feedback-client.js` draws
with the foundation's chart module.

- **`GET /api/v1/feedback-kit.css`** carries:
  - the WebUI's design tokens for both base themes, generated from the
    themes, switched by the `theme` the parent sends in `ah.feedback.init`
    (and `ah.feedback.theme`), and overridden by the theme's resolved
    `tokens` when the parent sends them (every WebUI theme);
  - classless defaults for the native elements: text, headings, tables,
    inputs, selects, radios, checkboxes, sliders and buttons, looking like
    the WebUI's own controls;
  - the foundation's classes ([UI-Kit.md § Classes](Design-System/UI-Kit.md#classes)):
    layout (`ah-stack`, `ah-row`, `ah-grid`, `ah-split`, `ah-card`,
    `ah-compare`, `ah-callout`), tones (`ah-tone-<state>`), badges, tables,
    headline figures and button variants;
  - the question layer: the submit row (`ah-actions`), `[data-ah-title]`
    hiding when hosted, the diff block (`ah-diff`), the annotation
    affordances, and `ah-file-ref` with the referenced-files sidebar.

  An agent that writes plain semantic HTML and links the stylesheet gets a
  form that matches the WebUI.

- **Declarative fields in `feedback-client.js`.**
  - Every form control with a `name` is collected.
  - A `<button data-ah-submit>` posts `AhFeedback.submit(values)` with those
    values, typed by the control: numbers for `type=number|range`, booleans
    for checkboxes, arrays for multi-selects and repeated names.
  - `data-ah-required` blocks submit until the field is filled.
  - `data-ah-choice`, on the controls that make up the answer's choice or on
    an element containing them, marks the choice. A client that refuses an
    empty answer reads it: when every marked control is empty and the comment
    is empty, the answer says nothing and is refused (the fleet's questions
    app, isonim-pm `spec/FastHTML-Ask.md` § 4.4). Agent Harbor's
    clients accept the attribute and do not act on it yet.
  - Script is needed only for behaviour beyond that, such as a chart that
    redraws on a slider.
  - `AhFeedback.resize()` is automatic: the helper observes the body's size.
- **A tiny chart helper**, `AhFeedback.chart(el, spec)`, and its declarative
  form `<figure data-ah-chart='…'>`, which needs no script. It draws line, bar
  and scatter charts as inline SVG in the kit's palette, every theme, from
  `{type, x, series:[{name, values}], xLabel, yLabel}`. Plotting data, the
  most common custom content, then needs no library. Any other library must
  be inside the content directory, because the CSP forbids CDNs
  ([CSP applied to served content](#csp-applied-to-served-content)).
- **Templates.** The kit ships template content directories, which are also
  the Storybook stand-ins' examples
  ([WebUI-Task-Details-Page.md → TDP-REQ22](WebUI-Task-Details-Page.md#tdp-req22-outstanding-feedback-requests-are-rows-at-the-top-of-the-central-column)):
  - a chart with a control;
  - three designs to compare;
  - a confirmation with a diff and a diagram;
  - a notice with a video;
  - a portable decision: numbers, a declarative chart, a table and a choice,
    written with the kit's classes only.

  An agent starts from the nearest template. Only the portable decision is
  inside the portable subset; the others need a script, nested pages or a
  video, which the WebUI renders and a native client cannot.

- **Learning cost.** The kit is optional, and plain HTML with hand-written
  `postMessage` keeps working. Its whole reference is one short page,
  `feedback-kit.md`, served at `GET /api/v1/feedback-kit.md`. The page is
  the instructions the authoring sub-agent is given (below), so the asking
  session's context carries none of it.
- _Observed by:_ a test that a template using only the kit renders, collects
  its fields and submits the typed values; the Storybook examples are built
  from the templates.

### The portable subset: forms that render without a browser

☐ Proposed (operator, 2026-12-02: "We can potentially limit the complexity of
the agent harbor HTML forms to a subset of HTML for which we can implement a
fast renderer.").

A custom form targets a **portable subset** of HTML and CSS, so that a client
with no browser engine can render it natively: a native desktop or mobile
application, a terminal client, or any client that wants a form on screen
without starting a web view. Such a client translates a portable form into its
own controls, so the form appears as fast as the rest of its screen and
looks like the client.

The subset is the feedback kit plus static content, `<video>` and `<audio>`
media, the safe vector subset of SVG (AFB-REQ7), and optional inline/content-directory `<script>` (per AFB-REQ6 and UIK-REQ4:
declarative markup and declarative charts stay the default; author script is
allowed when interactivity strongly improves the operator's decision, and
external script URLs remain disallowed):

- **Elements.**
  - Text and structure: `div`, `section`, `header`, `footer`, `p`, `h1`–`h6`,
    `span`, `strong`, `em`, `code`, `pre`, `blockquote`, `ul`, `ol`, `li`,
    `dl`, `dt`, `dd`, `hr`, `br`, `details`, `summary`, `figure`,
    `figcaption`.
  - Tables: `table`, `thead`, `tbody`, `tr`, `th`, `td`.
  - Media: `img`, `video`, and `source`, whose source is a file of the content
    directory or a `data:` URL (with `controls`, `poster`, `muted`, `loop`,
    `playsinline`, `autoplay`, `width`, `height`, `type`); `a`, which opens
    outside the form, except `a` with class `ah-file-ref` and an `href` into
    `files/`, which opens the referenced file in the client's sidebar
    ([Referenced files](#referenced-files)).
  - Scripting: `script` (inline or referencing a file inside the content
    directory; no external URLs), run within the surface's sandbox.
  - Controls: `form`, `label`, `fieldset`, `legend`, `input` of type `text`,
    `number`, `range`, `checkbox`, `radio`, `email`, `url` and `date`,
    `select`, `option`, `textarea`, and `button` with `data-ah-submit`.
- **Attributes.** `name`, `value`, `type`, `min`, `max`, `step`, `checked`,
  `selected`, `multiple`, `placeholder`, `required`, `data-ah-required`,
  `data-ah-choice`, `data-ah-submit`, `id`, `for`, `class`, `alt`, `src`,
  `poster`, `controls`, `muted`, `loop`, `playsinline`, `autoplay`, `width`,
  `height`, `href`, `colspan`, `rowspan`, `open`, `style`.
- **CSS.** The kit stylesheet, its layout classes and its `--ah-*` tokens.
  Author CSS, in a `<style>` element or a `style` attribute, is limited to:
  - display (`block`, `inline`, `flex`, `grid`, `none`), flex and grid
    layout, `gap`;
  - the box model (`margin`, `padding`, `border`, `width`, `height` and their
    minimum and maximum);
  - `color`, `background-color`, `border-radius`;
  - font size, weight and style, `text-align`, `line-height`;
  - `var()` references to the kit's tokens.

  Selectors are element, class and id selectors and their descendant and
  child combinations. There are no `@import` rules, animations, transitions,
  fixed or absolute positioning, or pseudo-elements.

- **Media & vector graphics (AFB-REQ7).** `audio`, with `source`, whose
  source is a file of the content directory or a `data:` URL (`controls`,
  `preload`, `muted`, `loop`, `src`, `type`). Inline `svg` limited to the
  safe vector subset: the elements `svg`, `g`, `rect`, `line`, `polyline`,
  `polygon`, `circle`, `ellipse`, `path`, `text`, `tspan`, `defs` and
  `clipPath`; geometry, paint, stroke, text and transform presentation
  attributes (`viewBox`, `preserveAspectRatio`, `clipPathUnits`, `xmlns`,
  `x`, `y`, `x1`–`y2`, `cx`, `cy`, `r`, `rx`, `ry`, `d`, `points`, `dx`, `dy`,
  `fill`, `stroke` and the `stroke-*` attributes, the opacities, `transform`,
  `text-anchor`, `dominant-baseline`, the `font-*` attributes and
  `clip-path`), plus `id`, `class`, `role`, `aria-label` and `aria-hidden`.
  Inside `svg` there is no `script`, `foreignObject`, animation (`animate*`,
  `set`), `filter`, `image`, other external reference, or `on*` attribute. An
  `img` may show an SVG file of the content directory or a
  `data:image/svg+xml` URL. A client renders these through add-on modules
  (audio, video and a modular in-process SVG add-on built on a mature
  library), compiled in only where needed; a client without the module shows
  the form as it shows a non-portable one.
- **Charts.** A chart is written declaratively, as
  `<figure data-ah-chart='{"type": ..., "x": ..., "series": [...]}'>`
  with the spec of `AhFeedback.chart`, so a portable form needs no script to
  plot data.

**The definition lives here, and a validator applies it.** ✓ The allowlist
and the validator exist (UIK-M2): `assets/feedback-kit/feedback-portable-subset.json`,
generated from `FEEDBACK_PORTABLE_SUBSET`, and `validatePortableForm`
(`webui/shared/src/lib/feedback-portable-subset.ts`). The allowlist adds to the
lists above the UI kit's classes ([Design-System/UI-Kit.md § The portable subset](Design-System/UI-Kit.md#the-portable-subset)),
the ARIA states the kit styles and `role`, and the page skeleton (the kit's
stylesheet and helper); an `ah-` class the kit does not define is a violation.
☐ Proposed, not built: the server serves the subset as a machine-readable
allowlist (`GET /api/v1/feedback-portable-subset.json`) and validates a
request's content directory against it on creation. It records `portable: true`, or `false`
with the first violations (element, attribute, property or selector, with
the file and line). The fork that authors a form targets the subset by
default and runs the validator before creating the request
([Who authors a custom form](#who-authors-a-custom-form-a-forked-sub-agent)).

**A form outside the subset still works in the WebUI.** Content that needs
more, such as a live preview in a nested iframe or a form with behaviour the
declarative fields cannot express, is allowed. It is marked `portable: false`,
and a client without a browser engine shows its title and prompt with an
action that opens it in the WebUI. The request's create call returns the
violations, so an author who meant to stay portable sees why it did not.

The WebUI keeps rendering every form in its sandboxed iframe, portable or
not; nothing in this subsection changes how the WebUI renders a form.

_Observed by:_ every kit template validates with its updated verdict under
AFB-REQ6 (`portable-decision`, `notice-video`, and scripted templates with
allowed CSS/markup validate as portable; disallowed external script URLs,
disallowed CSS properties or selectors, and unknown `ah-` classes report
violations); a test form using each element, attribute and CSS property of the
allowlist (including `<video>`/`<source>` and inline `<script>`) validates as
portable. Under AFB-REQ7 the `notice-audio` and `inline-svg-diagram` fixtures
validate as portable, while an external `<audio>` source and an `<svg>` holding
`foreignObject`, `script`, `filter`, an external `image` or an `on*` attribute
each report a violation.

### Who authors a custom form: a forked sub-agent

☐ Proposed (operator, 2026-11-19: "the guidance should be that custom form
creation should be executed by a sub-agent created from a fork of the session
that needs to ask for user input").

When a session needs a `custom_form` (or rich attachments for a structured
request), it does not author the content itself:

1. It **forks** itself into a sub-agent. The fork inherits the session's
   context, so it knows what is being asked and why.
2. The fork receives the kit's reference (`feedback-kit.md`), the
   templates and the authoring guide
   ([ah-lib/guides/Authoring-Questions-For-Operators.md](../ah-lib/guides/Authoring-Questions-For-Operators.md)).
3. The fork writes the content directory, checks it, and creates the request.
   It targets the portable subset
   ([The portable subset](#the-portable-subset-forms-that-render-without-a-browser))
   and runs its validator unless the form needs more. To check the rendering, the fork renders the content in a headless browser and reviews
   the screenshots, the loop of
   [ah-lib/guides/Visual-Design-Iteration.md](../ah-lib/guides/Visual-Design-Iteration.md).
4. The fork returns the request id to the parent. The parent waits for the
   response as usual ([Feedback lifecycle](#feedback-lifecycle)).

The parent's context stays free of HTML, screenshots and kit details. The
agents' instructions for asking the user
([Manager-Agent.md](Manager-Agent.md), the agent prompt that introduces
feedback requests) state this rule. A structured request with no content
directory (`question`, `options`, `confirmation`, `information` with plain
text) needs no fork.

## Feedback lifecycle

```
┌──────────────────┐    create     ┌──────────────────────┐    upload    ┌───────────────────┐
│  SDK code        │──────────────▶│  POST /tasks/{tid}/  │             │  PUT /…/content/ │
│  (TS / Python)   │               │  feedback            │             │  {path}           │
└──────────────────┘               └──────────────────────┘             └───────────────────┘
        │                                                                          │
        │  (returns {id, status: "pending", links})                                 │
        │◀─────────────────────────────────────────────────────────────────────────┘
        │
        │  (agent may now block on  ┌──────────────────────────────────────────────┐
        │  GET /feedback/{fid}      │  WebUI fetches feedback list, sees pending,  │
        │  or subscribe to SSE,     │  opens FeedbackResponse component.           │
        │  per SDK style)           │                                              │
        │                           │  For structured types: native controls.      │
        │                           │  For custom_form (or any with contentDir):   │
        │                           │  iframe = /content/index.html                │
        │                           │  postMessage(submit) → proposal → Commit     │
        │                           │  (parent control) → POST /respond            │
        │                           └─────────────────────┬────────────────────────┘
        │                                                 │
        │  (SSE feedback_responded event fires; agent's    │
        │  blocking await resolves; the answer is also     │
        │  delivered into the session; or supervisor sees  │
        │  the response on its next session.)              │
        ▼                                                  ▼
   Agent continues                              Response persisted in DB +
                                                milestone file audit trail
```

**Delivery on the originating channel.** Creation records the request's
origin: the channel its task arrived on, copied from the task (or given
explicitly as `origin`). A request with neither is refused, never defaulted.
When the request is published (at creation, or after its staged content is
uploaded; §2 below) the server delivers it on that channel — in full when the
channel has every capability the request needs, otherwise as an announcement
that names what is missing and links to a surface that serves the request
(the WebUI / Agent Harbor app task page) — and records the delivery on the
request (`delivery`). An annotated request on a channel without a drawing
surface is therefore announced with a link, not shown as a picture the user
cannot mark. See
[Communication-Channels.md §Channel Symmetry](Communication-Channels.md#channel-symmetry).
Delivery is durable: a request whose server stopped before delivering it is
delivered by a recovery sweep once the server is back, and a send interrupted
with an unknown outcome is never repeated on a channel that cannot recognise
the repeat (it is recorded `failed`, the request still answerable at its link)
— see
[Communication-Channels.md §Delivery survives a restart](Communication-Channels.md#delivery-survives-a-restart).

Error / timeout branches:

- The agent supplies a `timeout` when creating the request. After it
  elapses, the server transitions the request to `expired` and emits a
  `feedback_expired` SSE event.
- The agent (or supervisor) can withdraw a pending request via
  `DELETE /api/v1/tasks/{taskId}/feedback/{feedbackId}`. Withdrawal retracts
  the delivery from the channel that carried it — the platform message is
  deleted where possible, a withdrawal notice is posted where not, and an
  Agent Harbor surface's feed marks it retracted — so no announcement is left
  pointing at a request that no longer exists. This holds when the request is
  withdrawn while its delivery is still being sent: the sender retracts the
  message once it lands, and a crash on either side leaves the retraction to
  the recovery sweep. A retraction the channel could not take right now (it
  was unreachable) is retried with a growing delay, and a delivery whose
  outcome was never known is retracted by a withdrawal notice
  ([Communication-Channels.md §Withdrawal retracts the delivery](Communication-Channels.md#withdrawal-retracts-the-delivery)).
- The user can dismiss the iframe (`ah.feedback.cancel`) without
  submitting. The request stays `pending` and can be answered later.

## Comments and in-place revisions

_Serves: AFB-REQ3, AFB-REQ4, AFB-REQ5._ ☐ Proposed, not built.

**A comment does not answer.** Every surface that shows a pending request has a
comment strip below the form. Sending it records a comment on the request and leaves
the request `pending`; the response, when it comes, is still given with
`POST /respond`. A comment is

```json
{ "id": "c-01JF…", "ts": "2026-12-16T12:30:00Z", "author": "user" | "agent" | "manager",
  "by": "alice@acme.dev", "surface": "webui" | "tui" | "editor" | "<channel>",
  "revision": 1, "text": "Which commit is this measured on?" }
```

kept in order with the request (`GET /api/v1/tasks/{tid}/feedback/{fid}/comments`;
`POST` the same path with `{text}` adds one) and mirrored into the content
directory's `comments.jsonl`, one comment per line, for clients that read the
directory. A comment's `revision` is the revision the person was looking at.

_Approved 2026-12-20 by ZK (q-20261220T221920-51d647)_: the Manager's comments on a feedback request. A comment posted with a Manager's token is recorded with author `manager`, with the Manager's name and a link to the token's Manager session ([Manager-Agent.md → The record of a Manager act](Manager-Agent.md#the-record-of-a-manager-act)): the
Manager asking the asker to refine the request before it presents it
([Manager-Agent.md → Enhancing a question before it is presented](Manager-Agent.md#enhancing-a-question-before-it-is-presented)).
It is delivered as a person's comment is, framed as the Manager's words, not the
operator's.

**Delivery.** A person's comment is delivered to the asking session on its
notification channel as a class 3 event of kind `feedback.commented`
([Agent-Notification-Channel.md](Agent-Notification-Channel.md)), with the follow-up
`ah feedback show <id> --comments`. As with `session.messaged`, the event quotes the
comment (at most 160 characters) only in a frame that names the commenter the hub
vouches for and marks the text as that person's words, data rather than instructions;
otherwise it is a pointer alone. A session with no active channel gets the comment on
its next turn through the durable inbox, as a response would. `ah feedback show <id>`
prints the thread whenever there is one, and `--comments` asks for it explicitly; the
JSON form always has `comments`.

**A revision replaces the request in place.** The asking session (its task's
credentials) can revise a pending request:

```
PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}
{ "revision": 1, "question"?: "…", "options"?: [...], "attachments"?: [...],
  "contentDir"?: "…", "attachFiles"?: [...], "attachDiffs"?: [...], "note"?: "Measured on 3f2a9c1." }

→ 200 { "id": "fb-…", "revision": 2, "updatedAt": "…", "portable": {...}, "referencedFiles": [...] }
```

- `revision` is the revision the agent revised from; a stale one is `409` with the
  current revision. A request that is not `pending` (responded, expired, withdrawn) is
  `409` and stays as it was.
- The new content is staged beside the old and swapped in by renames, every entry but
  `comments.jsonl`, with the request record last, so a reader never sees half of a
  revision. The referenced files are packaged again from the new page, the portable
  check runs again, and the comment thread is kept. A `note` is appended to the thread
  as the agent's comment, so the person sees what changed.
- The revision is recorded in the audit trail (`* Feedback Log`, a `Revision 2` entry)
  and announced to every surface showing the request as the SSE event
  `feedback_updated` with the new revision.

**Surfaces reload without losing the draft.** On `feedback_updated` a surface
reloads the request at the new revision, the iframe or the native form, and restores
what the person had entered into each field whose `name` and control type the new
revision still has; a field the revision removed drops its value, and a field whose
options changed keeps the value only if it is still an option. A response carries the
revision it was given on, and a response to a stale revision is `409`, so the person
sees the new revision before an answer to the old one is recorded.

_Observed by:_ a comment on a pending request appears on the session's
`ah agent notifications` and in `ah feedback show --comments` while the request stays
pending; a revision bumps `revision`, keeps the thread and appends the note, re-packages
the referenced files, and reloads the WebUI and the terminal client with the draft of an
unchanged field kept; revising a responded or withdrawn request is refused with `409`.

## Tags

_Serves: AFB-REQ8, WINBOX-REQ4._ ☐ _Approved 2026-12-26 by ZK (AFB-REQ8, WINBOX-REQ4)._

Tags are free-form strings such as `sitting-at:workstation`, `bios` or
`release-gate`. The asking agent sets them when it creates the request. Any caller
allowed to change them (see "Who changes them" below) may add, remove, replace or
clear them at any time while the request exists. It does so through REST, the
TypeScript REST client, or the CLI (`ah feedback tag`, `ah inbox tag`).
Every surface that shows the question shows its tags, and the inbox is searched by
them.

A request's `tags` is an ordered list of free-form strings. The server normalizes
every list it is given, the same way at creation and on every change:

- each tag is trimmed of surrounding whitespace; a tag left empty is dropped;
- a tag holding a character of the Unicode general categories `Cc` (control),
  `Cf` (format: bidirectional embeddings, overrides, isolates and marks,
  zero-width characters, the soft hyphen, the byte-order mark, tag characters),
  `Zl` (U+2028) or `Zp` (U+2029) is refused (`400`), so a tag cannot inject
  control, bidirectional or zero-width format, or line/paragraph-separator code
  points; the refusal names the code point;
- a tag with `#` right after whitespace inside it (`a #b`) is refused (`400`):
  tags are shown as `#tag`, so it would read as two tags;
- a tag longer than 128 bytes (UTF-8) is refused (`400`);
- duplicates are dropped, compared ignoring case, keeping the first spelling and
  its place (tags keep the case they were given: `BIOS` stays `BIOS`, and a later
  `bios` is a duplicate of it);
- a list of more than 32 tags after this is refused (`400`).

A refusal names the tag and the rule. Tags carry no structure the server reads: a
colon in `sitting-at:workstation` is part of the tag. A request created without
`tags` has none (`[]`), as does every request stored before tags existed.

**Changing them.** Tags change at any time while the request exists, whatever its
status (a pending request's tags are what the inbox searches; an answered one's are
its record). The change is one call:

```
PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}/tags
PATCH /api/v1/sessions/{sessionId}/feedback/{requestId}/tags
Content-Type: application/json

{ "add"?: ["release-gate"], "remove"?: ["bios"], "set"?: ["a", "b"], "clear"?: true }

→ 200 OK  { "id": "…", "taskId": "…", "sessionId": "…", "tags": ["a", "b", "release-gate"] }
```

The operations apply in this order: `clear` (empties the list) or `set` (replaces
it; `clear` and `set` together are `400`), then `remove` (each tag that equals one
of the list's, ignoring case), then `add` (appended in order, a duplicate dropped).
The result is normalized as above, and a body that names no operation is `400`. The
session route finds the request by its id among the requests that session raised
(`404` otherwise), so `ah inbox tag` can act on an inbox item by its session and
`requestId`. A change that leaves the list as it was writes nothing, wakes no
reader, logs nothing, and still answers `200`. On a daemon, the session route
forwards a change for a connected server's session to that server, which applies
it ([REST-Service/API.md → List / get / respond / withdraw](REST-Service/API.md#list--get--respond--withdraw)).

**Tags from other servers.** A connected server, or a hand-off target whose request
is mirrored here, may not enforce these rules (an older server, or one not trusted).
Its tags are cleaned wherever they enter: every `Cc`, `Cf`, `Zl` or `Zp` character is
removed, and each tag is trimmed, cut to 128 bytes and dropped when empty, when it has
`#` right after whitespace, or when it is a case duplicate, at most 32 kept
(`ah_rest_api_contract::sanitize_remote_tags`). The CLI prints any such character as
`\u{XXXX}`, never raw. A mirror's tags follow the remote request's while both wait; a
local `PATCH` on a mirror is refused (`409`).

A change wakes the inbox's live readers: `GET /api/v1/inbox/events` sends a
`changed` frame with reason `rank` (an item's content changed), and every surface
showing the item reads it again under its own refresh rule
([WebUI-PRD.md → WINBOX-REQ1](WebUI-PRD.md#winbox-req1-show-all-in-the-bells-list-opens-the-inbox-page-every-item-as-a-long-list-of-cards-statusproposed),
"A read never takes a form away"). The request's session log records a
`feedback_tags_changed` event (`{ "feedbackId", "tags" }`).

**Where tags show.** `tags` is on every feedback request the API returns
(`FeedbackResponse`), on the inbox item of an `async_feedback` request, and on a
`blocked_question` item whose `requestId` names a feedback request
([REST-Service/API.md § Inbox](REST-Service/API.md#inbox)). `GET
/api/v1/tasks/{taskId}/feedback?tag=<tag>` lists only the requests carrying the tag
(ignoring case), and `GET /api/v1/inbox?q=` searches them
([Inbox-Prioritization.md § Searching the inbox](Inbox-Prioritization.md#searching-the-inbox)).

**Who changes them.** Any REST caller that may create or withdraw a request on the task
may change its tags (`ah feedback tag`, `ah inbox tag`, `js-libs/rest-client`'s
`updateFeedbackTags` and `updateSessionFeedbackTags`): an agent with REST access, a
worker session, the operator. Neither a restricted Manager token (FM23) nor
`TaskOrchestrationSDK`'s `AhSdkToken` (`crates/ah-rest-server/src/sdk_auth.rs`, which
allows `GET`, `POST`, `PUT` and `DELETE` under `/feedback`, so `tags` on creation and
reads work, while `PATCH` is refused `403`) may call `PATCH …/tags`: neither tags route
is on the Manager-token or `AhSdkToken` `PATCH` allowlist
(`crates/ah-rest-server/src/manager_consent.rs`, `sdk_auth.rs`), so both get `403`.
Adding them is left to an explicit operator decision on token scope; until then a
caller holding only a Manager or SDK token passes initial `tags` on creation and asks
the operator or a REST-authenticated caller to re-tag.

## Speculative exploration

While a request is pending, the agent may research every answer it might
receive and let the answer prune that research
([Design-First-Product-Development.md](Design-First-Product-Development.md)
§ "Speculative research, pruned by answers"). The speculation is **recorded on
the request**, not left implicit in which sessions happen to be running: the
moment one of those sessions exits, "which directions were being explored, and
by whom" would otherwise be unanswerable — and pruning cancels sessions, whose
rows the daemon then deletes.

```typescript
interface FeedbackExploration {
  /** At most this many answers are `exploring` at once; the excess is `queued`. */
  maxConcurrent: number; // 1..64
  /** The candidate answers, in the order the explorer took them up. */
  answers: ExploredAnswer[];
}

interface ExploredAnswer {
  /** The id of one of the request's options. */
  answer: string;
  /** The session exploring it. Absent while queued. */
  sessionId?: string;
  state: 'queued' | 'exploring' | 'kept' | 'pruned';
  /** On a kept answer: the session continuing its research under the
   *  narrowed brief, in the workspace the explorer held. */
  continuationId?: string;
}
```

The record is returned as `exploration` on the request (`GET .../feedback/{fid}`
and the list), and written whole with:

```
PUT /api/v1/tasks/{taskId}/feedback/{feedbackId}/exploration
Content-Type: application/json

FeedbackExploration

→ 200 FeedbackResponse   (the request, carrying the stored exploration)
```

Only an `options` request with top-level `options` can be explored: its
options are the candidate answers, which is what makes "the answer excludes
this direction" decidable. A request that asks `questions` cannot be explored,
because it has no top-level options to explore; every write of an exploration
for it is refused (`400`). Every write is checked before it is stored:

- **Against the request** (`400`). Every explored answer is one of the request's
  options, answer and session ids are distinct, an `exploring` or `kept` answer
  names its session and a `queued` one has none, a `continuationId` appears only
  on a `kept` answer, and no more answers are `exploring` than `maxConcurrent`
  allows. The record agrees with the request's lifecycle: while it is
  **pending** nothing is `kept`; once it is **answered**, every answer is `kept`
  or `pruned`, and an answer is `kept` exactly when the response's
  `selectedOptions` chose it; once it is **withdrawn** or **expired**, every
  answer is `pruned`.
- **Against the stored record** (`409`). Answers are only ever added, pruning is
  final, and an answer keeps the session (and the continuation) it was given. A
  write whose stored record changed since the writer read it is also `409`.
- **Against the task** (`400`). Every session the record newly names belongs to
  the request's task in the caller's tenant. A session the stored record already
  named is not re-checked once it is pruned, because cancelling it deleted its
  row — which is why the record exists.

The record is stored in `feedback_requests.exploration`; the TaskOrchestrationSDK
writes it with `feedback.explore(feedbackId, exploration)`. `ah exec speculate`
(`ah-lib/loops/speculative-research.ts`) is the loop that maintains it: it
records the speculation before the first branch launches and after every
change, cancels the excluded sessions when the answer arrives (releasing their
workspaces), and records the continuation that carries each kept direction on.

## Status enum

```
pending    — Awaiting a response.
answered   — User submitted a response.
expired    — Timeout reached without a response.
withdrawn  — Agent or supervisor cancelled the request.
```

☐ A withdrawn request records why (`withdrawReason`). `superseded` is the reason the
server gives a Manager's reframed question (`reframes`, below) whose original question was
answered another way, or disappeared, before the reframed one was answered: the operator
answered it in the agent's session or through **Ask the agent's question instead**, or the
agent moved on or its session ended
([Manager-Agent.md → A sub-agent's question](Manager-Agent.md#a-sub-agents-question-answer-reframe-or-pass-on-fm-req55);
approved 2026-11-27 by ZK (ah-manager-questions q2); not built).

(`responded` and `answered` are synonyms; the implementation uses
`answered`. The spec uses `answered` consistently. WebUI components
treat them as one and the same.)

## Wire contract — language-agnostic HTTP calls

Every language wrapper ultimately reduces to four HTTP calls. Any agent
in any language can implement them directly without depending on a
specific binding.

### 1. Create the request

```
POST /api/v1/tasks/{taskId}/feedback
Content-Type: application/json

{
  "type": "options" | "question" | "confirmation" | "information" | "custom_form",
  "question": "Markdown text",
  "options"?: FeedbackOption[],
  "attachments"?: MediaAttachment[],
  "contentDir"?: "string (workspace-relative path)",
  "timeout"?: "24h" | "30m" | ISO-8601 duration,
  "sessionId": "01HVZ6...",
  "context"?: { /* arbitrary JSON the WebUI can use for grouping */ },
  "origin"?: { "channel": "launcher" },  // normally omitted: copied from the task
  "attachFiles"?: [{ "path": "src/foo.rs", "lines"?: [10, 40] }],
  "attachDiffs"?: ["3f2a9c1"],
  "autoAttach"?: true,                   // false: package only attachFiles / attachDiffs
  "priorityBoost"?: false,               // the asker asks for one level sooner (never urgent)
  "boostReason"?: "string",              // why, at most 160 characters; implies priorityBoost
  "tags"?: ["bios", "sitting-at:workstation"]  // free-form, normalized (§ Tags); default []
}

→ 201 Created
{
  "id": "fb-01HVZ6...",
  "taskId": "01HVZ6...",
  "type": "options",
  "status": "pending",
  "links": {
    "self":    "/api/v1/tasks/{tid}/feedback/{fid}",
    "respond": "/api/v1/tasks/{tid}/feedback/{fid}/respond",
    "content": "/api/v1/tasks/{tid}/feedback/{fid}/content/"  // present iff contentDir is set or type is custom_form
  },
  "createdAt": "2026-05-12T10:00:00Z",
  "expiresAt": "2026-05-13T10:00:00Z",
  "origin": { "channel": "launcher" },        // the channel recorded on the request
  "delivery": { "channel": "launcher", "mode": "request", "needs": [...], "unmet": [], "link": "...", "state": "delivered", ... },
  "portable"?: { "conforms": false, "violations": [{ "file": "index.html", "line": 12, "kind": "element", "name": "script" }] },
  "revision": 1,
  "tags": ["bios", "sitting-at:workstation"],
  "referencedFiles"?: [{ "id": "f1", "label": "crates/ah-recorder/src/link_resolver.rs", "origin": "host:/…/link_resolver.rs", "kind": "file", "src": "files/ah-recorder--src--link_resolver.rs", "size": 18211 }],
  "packaging"?: [{ "mention": "config/.env.local", "outcome": "blocked", "reason": ".env*" }]
}
```

☐ `revision`, `referencedFiles` and `packaging` (proposed, not built): the
request's revision ([Comments and in-place revisions](#comments-and-in-place-revisions)),
the snapshots the executor packaged, and every mention or attachment it did not
package with the reason ([Referenced files](#referenced-files)).

☐ `portable` (proposed, not built) is present when the request has a content
directory. It reports whether the content conforms to the portable subset
([The portable subset](#the-portable-subset-forms-that-render-without-a-browser)),
and the first violations when it does not.

`origin` and `delivery` are described in
[Communication-Channels.md §Channel Symmetry](Communication-Channels.md#channel-symmetry);
a task with no recorded origin and a request without `origin` is `400`.

✓ `sessionId` is required (operator, 2026-11-27): every feedback request
names the session that asks it, so an async request is an inbox item of that session, and
a request without it is refused with `400`. The TypeScript and Python wrappers send the
session they are given, else `AH_SESSION_ID`, and with neither refuse before calling the
server.

☐ `priorityBoost` and `boostReason` (operator, 2026-12-17, ledger R83; proposed, not
built): the asking agent may ask the user to take this request one level sooner. The
CLI form is `ah feedback create ... --priority-boost [--boost-reason "<why>"]`;
`--boost-reason` implies the boost, and `--from-tool` also reads `priority_boost` and
`boost_reason` from the tool call's payload. The reason is trimmed, its whitespace
collapsed, and cut to 160 characters. The server records both on the request and
returns them, and the inbox raises the request's item one level: `low` to `normal`,
`normal` to `high`, a `high` item stays `high` and is marked boosted
([Inbox-Prioritization.md → Next-Item Selector](Inbox-Prioritization.md#next-item-selector),
"Agent asked"). A boost never reaches `urgent`: only the user sets that, on the
session ([Session Priority](Inbox-Prioritization.md#session-priority)). The boost
belongs to the one request; the session's own level is unchanged. A manager agent
triaging the request before the user may clear it. Agents boost sparingly
([Authoring Questions for Operators](../ah-lib/guides/Authoring-Questions-For-Operators.md)).

☐ Two requests are raised by the server itself rather than sent to this endpoint
(ah-manager-questions q6):

- A request mirrored from a task handed off to another server names the session that
  handed the task off. The agent that asked runs on the other server; here the hand-off
  session stands for it, and the answer still reaches the agent through the relay.
- A human-response wait's request ([Graph-Workflows.md](Graph-Workflows.md)) names no
  session, because whoever starts a wait may run in none (a workflow node, an `ah exec`
  script). So may any other request the server raises outside a session.

_Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._

☐ A request that names no session is still an inbox item (operator, 2026-12-04, q6:
"They need to reach the inbox"). It is listed and answered like any other, and opens on
its task's page. There the parts that need a session (the agent activity feed, the
instructions composer, the terminal) are empty or absent, and the request's form works
as usual ([Inbox-Prioritization.md → How the server serves it](Inbox-Prioritization.md#how-the-server-serves-it)).
_Approved 2026-12-10 by ZK (ah-manager-questions q6: sessionless inbox requests)._

### 2. Upload content files (optional, remote agents)

```
PUT /api/v1/tasks/{taskId}/feedback/{feedbackId}/content/{path}
Content-Type: <mime>

<file bytes>

→ 200 OK
{ "path": "assets/sidebar.png", "size": 84231, "etag": "\"abc\"" }
```

`{path}` is path-traversal-safe (no `..`, no absolute prefixes). The
server creates parent directories as needed. `PUT` is idempotent and
fully replaces the file.

**Content is sealed when the request is published.** A request created with
`"staged": true` is neither delivered nor answerable until
`POST /api/v1/tasks/{tid}/feedback/{fid}/publish`; its content can be uploaded
and deleted only while it is staged. A request created without it is published
at creation. Publishing records a manifest of the content (each path with its
SHA-256, and a digest over the manifest), then delivers the request. From then
on `PUT` and `DELETE` of its content are refused with `409`
`feedback_content_sealed`, and the server serves only files that match the
manifest, so content changed on disk in filesystem-direct mode is refused, not
shown. A response records the manifest digest it answered. To change what the
person sees, the agent withdraws the request and creates a new one.

```
GET    /api/v1/tasks/{tid}/feedback/{fid}/content/             # 200, lists files (JSON) when Accept: application/json; otherwise serves index.html
GET    /api/v1/tasks/{tid}/feedback/{fid}/content/{path}        # 200, serves file with CSP
DELETE /api/v1/tasks/{tid}/feedback/{fid}/content/{path}        # 200
```

### 3. Wait for a response

Two styles, agent's choice:

**Polling.**

```
GET /api/v1/tasks/{taskId}/feedback/{feedbackId}
→ 200 { status, response?, ... }
```

Poll until `status != "pending"`.

**SSE.** Subscribe to the session event stream and watch for
`feedback_responded` / `feedback_expired` / `feedback_withdrawn` events
carrying the `feedbackId`. Lower latency, no polling load.

**Blocking is safe for a session-bound request.** An agent that raised the
request with a `sessionId` and then blocks on this row is not deadlocking
itself: delivery of the answer is liveness-agnostic (see
[Session-Lifecycle § Unified Delivery](Session-Lifecycle.md#unified-delivery)),
so a live session with no registered structured-prompt consumer still receives
the answer over the PTY that wraps its TUI, and the row reaches `answered` in
the same transaction. The answer therefore arrives twice by design when the
agent is both blocked on the row _and_ reachable on a transport: once as the
row it is polling, and once as input in its session. The row is the answer
the agent acts on. The session copy is a notice of that same answer, not a
new instruction: it is framed as the answer to the request, naming the
request's `feedbackId` and its question, so an agent that has already acted
on the row recognises it and does nothing more. Nothing requires the agent to
consume the session copy.

### 4. Read the response

```
GET /api/v1/tasks/{taskId}/feedback/{feedbackId}
→ 200
{
  "id": "fb-...",
  "status": "answered",
  "response": {
    // Shape depends on `type`:
    // - question:     { text: string }
    // - options:      { selectedOptions: string[] }
    // - confirmation: { confirmed: boolean }
    // - information:  { acknowledged: true }
    // - custom_form:  whatever JSON the iframe posted
    // Any shape may also carry "annotations": FeedbackAnnotation[] (see "Annotations").
    "comment"?: "Optional free-text comment the WebUI lets the user append to any structured response"
  },
  "respondedBy": "user@acme.dev",
  "respondedAt": "2026-05-12T10:05:00Z"
}
```

The agent reads `response` and acts on it. For `custom_form`, the agent
is responsible for validating the shape — the server does no schema
enforcement, except for the reserved `annotations` key, which it validates
and resolves for every type.

## Language wrappers for the feedback endpoints

These ergonomic helpers wrap the four wire calls above. They are
shipped as part of the broader [TaskOrchestrationSDK](Task-Orchestration-SDK.md) — when the
Manager Agent's prompt is constructed the `feedback.*` namespace is
one of the capabilities the SDK advertises. The same wrappers are
usable from any agent code (not just the manager), but the manager is
the canonical caller.

### TypeScript

```typescript
import { feedback, MediaAttachment } from '@agent-harbor/sdk';

// Blocking style — pauses until the user responds or the timeout fires.
const { selectedOptions } = await feedback.ask({
  type: 'options',
  question: 'Which dashboard layout should we implement?',
  attachments: [{ type: 'image', src: 'assets/comparison.svg', caption: 'UX metrics' }],
  options: [
    {
      id: 'sidebar',
      label: 'Option A: Sidebar navigation',
      attachments: [
        { type: 'image', src: 'assets/sidebar.png', width: 600, height: 400 },
        { type: 'url', src: 'previews/sidebar/', width: 600, height: 400 },
      ],
    },
    {
      id: 'topnav',
      label: 'Option B: Top navigation',
      attachments: [
        { type: 'image', src: 'assets/topnav.png', width: 600, height: 400 },
        { type: 'url', src: 'previews/topnav/', width: 600, height: 400 },
      ],
    },
  ],
  contentDir: './feedback-content/', // SDK uploads everything under this dir
  timeout: '24h',
});

if (selectedOptions.includes('sidebar')) {
  /* … */
}

// Non-blocking style — agent fires-and-continues.
const requestId = await feedback.queue({
  type: 'confirmation',
  question: 'Proceed with the database migration?',
  contentDir: './feedback-content/migration/',
});

// Custom form — full HTML, response is whatever the iframe posts.
const customResult: { memoryBudgetMb: number; reviewer: string } = await feedback.ask({
  type: 'custom_form',
  question: 'Tune the migration parameters',
  contentDir: './feedback-content/migration-tuner/',
});
```

### Python

```python
from agent_harbor import feedback

result = await feedback.ask(
    type='options',
    question='Which dashboard layout?',
    options=[
        {'id': 'sidebar', 'label': 'Sidebar', 'attachments': [...]},
        {'id': 'topnav',  'label': 'Top nav', 'attachments': [...]},
    ],
    content_dir='./feedback-content/',
    timeout='24h',
)

if 'sidebar' in result['selectedOptions']:
    ...
```

### Both SDKs share these behaviors

1. They create the request via `POST .../feedback`, capturing the id. If
   `contentDir` is set, they create it staged (`"staged": true`).
2. If `contentDir` is set, they walk the directory and upload each file
   via `PUT .../content/{rel_path}` in parallel (4-way concurrency by
   default), then publish the request (`POST .../feedback/{fid}/publish`).
   Filesystem-direct mode is detected via a server capability probe and
   skips the upload, not the publish.
3. They wait for the response — SSE if the SDK has an event bus
   subscription, otherwise polling at 2 s intervals.
4. They convert the JSON response to the language-native shape (e.g.
   `selectedOptions: string[]` for TypeScript options responses).
5. `ask` raises a `FeedbackTimeout` / `FeedbackWithdrawn` /
   `FeedbackExpired` exception when the response is not `answered`.

## Security and abuse

- **Iframe sandbox is non-negotiable.** The WebUI MUST set
  `sandbox="allow-scripts"` on every feedback iframe. No `allow-forms`
  (forces `postMessage`), no `allow-same-origin` (preserves null origin
  inside the iframe), no `allow-popups`, no `allow-top-navigation`.
- **Path-traversal.** All content path inputs (uploads, reads, deletes)
  must reject `..`, leading `/`, `\\`, and any path that resolves
  outside the feedback directory after normalization.
- **Content size cap.** Each file upload is capped at 50 MiB; total
  directory size per feedback is capped at 500 MiB. Configurable
  per deployment.
- **MIME enforcement.** The server determines `Content-Type` from a
  trusted extension table when serving, not from the agent's upload
  request. Unknown extensions are served as `application/octet-stream`.
- **Auth.** Reads of content require the same task-scoped credentials
  as other Task endpoints — content is not public. Writes require agent
  credentials. The iframe itself loads without credentials (sandbox =
  null origin) but the WebUI fetches with the user's session cookies
  and embeds the response in the iframe via a same-origin URL, so the
  user's view is gated by the WebUI's own auth.
- **Origin/source check on postMessage.** Because the feedback iframe
  runs without `allow-same-origin`, the browser reports an opaque
  `"null"` origin. The WebUI verifies that origin, verifies
  `event.source` is the hosted iframe window, and then verifies the
  protocol, version, and feedback id before processing any message.
  Messages from any other origin/source or for any other feedback id
  are dropped silently.

## Persistence and audit

When the server creates or responds to a feedback request, it writes a
row to the database AND appends a record to the task's milestone file
under a `* Feedback Log` heading. The milestone-file record is the
durable audit trail; the database row is the index.

```org
* Feedback Log
** 2026-05-12T10:00:00Z  Request fb-01HVZ6...
   Type: options
   Question: Which dashboard layout should we implement?
   Content: .ah/feedback/{tid}/fb-01HVZ6.../ (manifest sha256:4c1e…)
** 2026-05-12T10:05:00Z  Response by user@acme.dev
   selectedOptions: [sidebar]
   Comment: Looks good, ship it.
```

**A reframed question** is a request a Manager creates for an inbox item. It carries
`reframes` (`inboxItemId`, `sessionId`, `requestId`), which the Manager sends and the server
checks names an item waiting in the organization's inbox; it is raised as the Manager's own
session ([REST-Service/API.md → Feedback](REST-Service/API.md#feedback)).

A subsequent agent session that reads the milestone file sees the full
history; the supervisor can quote it in its prompt; the WebUI can render
it as a timeline.

A request's speculative exploration (see "Speculative exploration") is part of
the database row and is returned with the request, so it outlives the sessions
it names.

A request's tags (see "Tags") are a column of its row (`tags`, a JSON array, `[]`
by default; the migration that adds it gives every existing row `[]`), so a
change survives a restart and every reader of the row sees it.

## Asynchronous questions from the LLM proxy

With [`active-proxy.rewrite-sync-questions`](Active-Proxy.md#asynchronous-question-rewrite)
on (AP-REQ1), the LLM proxy rewrites an agent's blocking question tool call
into a shell call of `<target-cmd> --tool <name>`, with the raw JSON arguments
in `--payload-file <path> --unlink` (a `0600` file the target reads and
removes) or on stdin (a here-document). `ah feedback create --from-tool` is the
native target. It reads the payload, maps the tool's question shape
(`AskUserQuestion` `questions[]` with `options[]`, `request_user_input`,
`ask_question`) onto a `question` or `options` request of the session it runs
in (`AH_SESSION_ID`), packages referenced files as any request does
(AFB-REQ1, AFB-REQ2), and prints the request id, its status and the
`ah feedback show --task <tid> <fid> --with-request` command to stdout. It
exits 0 once the request is created. A payload's optional `priority_boost` and
`boost_reason` become the request's `priorityBoost` and `boostReason`. The fleet
adapter `fleet-ask submit-from-tool` has the same argument and output contract.

## Cross-references

- [REST-Service/API.md §Feedback](REST-Service/API.md#feedback) — the
  concrete endpoint contracts.
- [Long-Horizon-Task-Execution.md §Human Feedback Integration](Long-Horizon-Task-Execution.md#human-feedback-integration)
  — where in the loop driver feedback is created and consumed; rich
  content preparation guidelines.
- [Communication-Channels.md](Communication-Channels.md) — channel
  symmetry: a request returns on the channel its task arrived on, served in
  full or announced with a link according to the channel's capabilities,
  and retracted on withdrawal.
- [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md) — the SDK
  surface that exposes `feedback.ask` / `feedback.queue` to the Manager
  Agent.
- [Editor-Support/Editor-Support.md](Editor-Support/Editor-Support.md)
  — the editor extensions consume the same SSE feedback events and the
  same iframe-rendering contract; the WebUI and the editors share one
  feedback renderer at parity.
- [Complete-REST-API.milestones.org](../milestones/Complete-REST-API.milestones.org)
  §M17 — the implementation milestone for this design.
