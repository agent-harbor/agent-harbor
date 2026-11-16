# Clickable Identifiers — Turning Agent Harbor's Unique Identifiers into Links

**Status:** Authoritative requirements approved by the developer; the design below serves them.
**Audience:** TUI/CLI developers, WebUI developers, REST/daemon owners
**Related:** [ah-agent-record.md](ah-agent-record.md) (SessionViewer UI),
[AHR-Event-Fusion.md](AHR-Event-Fusion.md) (the recorder's event pipeline),
[Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md),
[WebUI-PRD.md](WebUI-PRD.md) (Task Details page),
[WebUI-Terminal-Links.md](WebUI-Terminal-Links.md) (what a click, hover and key do in the WebUI terminal),
[Session-Handles.md](Session-Handles.md),
[Terminal-Multiplexers/TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md),
[Configuration.md](Configuration.md), [Auto-Daemonization.md](Auto-Daemonization.md),
[Milestones-Files.md](../ah-lib/specs/Milestones-Files.md), [Issue-Files.md](../ah-lib/specs/Issue-Files.md)

## Summary

Agents and people constantly print identifiers: file paths, milestone and issue IDs, authoritative
requirement IDs, git commits, session IDs, URLs. This spec defines one behavior shared by the terminal
SessionViewer (its native-TUI view and its Agent Activity view) and the WebUI Task Details page:
**every unique identifier Agent Harbor knows is visibly marked, and clicking it opens what it names.**

Agents cite identifiers inconsistently (a path may be absolute, relative or bare, with a `:line:col`
suffix; a commit may be long or short), most text that looks like an identifier is not one, and the
third-party TUI's screen scrolls and is rewritten constantly. Recognition is therefore a lookup in a
**registry of the identifiers that exist**, populated from several sources, run by **one annotation
stage** over everything a session shows, and tied at every moment to the screen as it is.

## Authoritative requirements

Stated by the developer on 2026-11-16. Namespace `CLK`. Only the developer changes these; the
design below serves them.

### CLK-AREQ1: Clicking a file path opens that file

A file path shown in a session's output (native TUI, Agent Activity cards, thoughts, tool results,
diffs) opens its file, in the same way in the terminal SessionViewer and the WebUI. Paths cited
absolute, workspace-relative, cwd-relative, bare or with `:line[:col]` all resolve. Text that names no
existing file is not a link. _Why:_ agents cite paths constantly and finding them by hand is slow.
_Observed:_ the real-agent E2E scenario in which a printed path is clicked on every surface.

### CLK-AREQ2: Every unique Agent Harbor identifier is clickable

Besides file paths, at least these kinds become links wherever they appear, and any further kind of
unique identifier Agent Harbor introduces joins the same mechanism by registering with it (no new
scanning or rendering code per kind):

- **milestone identifiers** (as defined by [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md)) and
  **issue identifiers** (as defined by [Issue-Files.md](../ah-lib/specs/Issue-Files.md));
- **authoritative requirement identifiers** (`<NS>-AREQ<n>`);
- **git commits**, in **long and short** (abbreviated) form;
- **session identifiers**: session ids (full and short), session names, and the `<host>:<name>`
  session handles of [Session-Handles.md](Session-Handles.md);
- **URLs** (`http` and `https`), which are not Agent Harbor identifiers but are links the WebUI
  terminal makes and must keep making.

Only text that is a real, currently known identifier becomes a link; plausible-looking text that
resolves to nothing stays inert. An identifier that resolves to several things (a bare `M6` in a
workspace with many milestone files, a short hash matching two commits) offers a choice. _Why:_
these identifiers are how agents and developers refer to work; each is one click from its content.
_Observed:_ per kind, a scenario prints the identifier and a click opens the right thing; a printed
non-identifier of the same shape is not marked.

### CLK-AREQ3: Clickable things are visibly marked, in one style across both viewers

A clickable identifier is visible as such without hovering, and the marking has **one style
definition per kind that the WebUI viewer and the TUI session viewer both apply** (the same color
and decoration, adapted only to what each medium can render). Hover and focus add an emphasis on top
of it. _Why:_ the user must see what can be clicked, and the two viewers must not drift. _Observed:_
golden screenshots/snapshots of both viewers for the same scenario, and a check that both read the
same style table.

### CLK-AREQ4: Every surface that shows session content supports it

The native-TUI view and the Agent Activity view of the terminal SessionViewer, and the activity
timeline and live terminal panel of the WebUI Task Details page. The same scenario file is asserted
on every surface.

### CLK-AREQ5: Matching is by an identifier registry with constant-time lookup

Identifiers are recognized by looking candidate tokens up in a **registry**, a table of every known
identifier that is **populated from various sources** (the workspace file index, milestone and issue
files, spec headings, the repository's commits, the session store, and later any other source) and
kept current as those sources change. The cost of deciding whether a token is a known identifier
**does not grow with the number of registered identifiers** (a hash or prefix-structure lookup, not
a scan over the registry), so scanning the whole visible screen on every change is cheap enough to do
continuously. This is a **non-negotiable constraint** (the registry is the required means, the
developer's words being "a registry which gets populated from various sources"; the matching target
is "O(0)", read as constant time per token, not an unreachable bound). _Observed:_ a benchmark
holding screen content fixed while the registry grows by orders of magnitude shows no growth in
scan time, and a budget for scanning a full screen (a soft target, set by measurement).

### CLK-AREQ6: What is marked and what a click opens always match what is displayed now

Whatever the third-party agent's TUI does to its screen, the marks a viewer shows, their styles and
what a click on them opens correspond to the content displayed at that moment. A click never opens
something other than what is under the pointer, and a mark never outlives the text it marks. _Why:_
a wrong target is worse than no link. _Observed:_ scenarios in which the agent's screen changes in
every way a TUI changes it (scrolling, in-place redrawing, clearing, resizing, switching screens),
each asserting the marks and a click against the screen as it is at that moment, driven through a
real PTY with the `tui-testing` primitives.

### CLK-AREQ7: What opens, per kind, is configurable in the TUI and fixed in the WebUI

In the WebUI the clicked content is shown in the sidebar that shows the session branch's changes
(for files, a diff when the session modified the file). In the TUI **each kind has its own
configurable "open" command** (for example an editor for files, a diff viewer for commits,
`ah session view` for session identifiers), with a sensible default per kind. A command can be
assigned to each kind independently of the others.

### CLK-AREQ8: Every split the viewer opens goes through one routine

Opening an editor, a diff viewer, a terminal, a follower pane (`show-sandbox-execution`) or any
other view beside the session uses **one shared routine**. Under an outer multiplexer that can split,
it splits through that multiplexer; where it cannot, it uses Agent Harbor's built-in multiplexer.
The layout is fixed: the pane running the session (the anchor) keeps half of the window and is
never split twice. The first request takes the other half as **one side split**, and each further
request **subdivides that side split** (later views stack inside it) instead of splitting the
session again. The routine marks the panes it opened so that the next request, and closing them,
can find them. _Observed:_ opening several kinds in a row leaves the session pane's size unchanged
and stacks the others in the side half, under tmux, under zellij and under the built-in multiplexer.

### CLK-AREQ9: Identifiers are recognized in one place, for every surface and every text source

One filter decides what is an identifier, and its output reaches **every** viewer: the terminal
SessionViewer's native-TUI view, the WebUI's native-TUI (xterm.js) view, and the Agent Harbor
timeline viewers in the TUI (Agent Activity) and in the WebUI, which show the LLM's text output
(thoughts, messages, tool results). Content from a third-party agent's terminal and text from the
LLM go through the same recognition, so no surface can disagree with another about what is
clickable and no kind needs its own per-surface scanning code. _Why:_ one implementation to keep
correct and fast, and parity between surfaces by construction. _Observed:_ a test that feeds the
same content through each source and asserts all surfaces receive the same marks; a review check that
no viewer contains its own identifier detection.

## Key implementation files and integration tests

Implementation: `crates/ah-identifiers/` (the registry, the kinds and their sources),
`crates/ah-recorder/src/link_resolver.rs`, `passthrough_recorder.rs` and `format.rs` (the annotation
stage and the recorded spans), `crates/ah-rest-api-contract/src/link_map.rs` and
`webui/shared/src/lib/hit-test.ts` (the two hit-test implementations),
`crates/ah-tui/src/click_to_open.rs` and `switchable.rs` (open decision, marks, hit zones),
`crates/ah-cli/src/editor_mux.rs` and `crates/ah-mux-ah/src/lib.rs` (the shared split routine),
`webui/shared/src/lib/terminal-links.ts`, `webui/shared/src/components/task-details/LinkifiedText.tsx`
and `webui/app/src/lib/file-link-opener.ts` (WebUI rendering and opening).
Integration tests: `crates/ah-tui/tests/click_to_open.rs`, `e2e_click_to_open.rs`,
`e2e_marks_follow_screen.rs`, `crates/ah-rest-api-contract/tests/hit_test.rs` (cross-language
conformance), `crates/ah-recorder/tests/annotation_stage.rs`, `link_spans_persist.rs`,
`crates/ah-identifiers/tests/`, `crates/ah-cli/tests/split_routine_tmux.rs`,
`tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs` and the Playwright
tests under `webui/e2e-tests/`.

## User-facing behavior

_Serves: CLK-AREQ1, CLK-AREQ3, CLK-AREQ4, CLK-AREQ7._

### Terminal (SessionViewer)

- Marked identifiers are visibly styled without hovering, in the style of their kind (see
  [Marking style](#marking-style)); hovering adds an emphasis, the cursor becomes a pointer
  affordance and a footer hint shows the open action. This holds in the native-TUI view and in the
  Agent Activity view.
- Clicking opens the target per the kind's open command (see [Opening](#opening)), in a side split
  made by the shared split routine ([Split routine](#split-routine)).
- If the mark carries **more than one** candidate target, a disambiguation popup lists them;
  selecting one opens it. Text that resolved to **zero** targets is never marked.
- A `:line[:col]` suffix on a file path opens the editor at that location.

Keyboard parity: a focused mark can be opened with `keys:activate-current-item`; the whole feature
is reachable without a mouse.

### WebUI (Task Details page)

- Marked identifiers in the activity timeline (thought text, tool output,
  `EDITED`/`READ`/`DELETED` cards, native-output blocks) and in the live terminal panel render as
  links in the shared style. What a click, a hover and the keyboard do in the terminal panel is
  specified in [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md).
- Clicking opens the target in the right **sidebar**: a file in the session's changes shows its
  diff (`handleFileClick` → `requestSessionFileDiff`), another file its content read-only, a commit
  its diff, a milestone, issue or requirement identifier the document at its place, a session
  identifier that session's page, a URL a new tab.
- A mark with multiple candidate targets renders a small popover menu; text with no target is not
  marked.

## Architecture: one registry, one annotation stage, a sidecar source map

_Serves: CLK-AREQ2, CLK-AREQ5, CLK-AREQ9._

The decision "this span of text is an identifier of kind K naming target T" is made by **one
annotation stage on the executor** (the process that drives the session, co-located with the
workspace and the recorder's model of the session's terminal) and travels with the content as a
**sidecar source map**. Clients only render marks and hit-test; they contain no recognition.

**Roles (do not conflate them):**

- **Executor** — the process running the agent and owning the workspace, the session's PTY and the
  vt100 grid. In local mode this is the recorder (`ah agent record` / the passthrough recorder); in
  remote mode an enrolled executor ([Executor-Enrollment.md](Executor-Enrollment.md)). It hosts the
  registry and the annotation stage.
- **Broker** (`ah serve`, or the local daemon) — relays content and source map from the executor to
  clients and persists them to the AHR. It resolves nothing, except that it is a **source** of the
  registry for what it owns (the sessions).
- **Client** — the TUI viewer or the WebUI. Renders the marks, hit-tests the pointer, opens targets.

### The registry

_Serves: CLK-AREQ2, CLK-AREQ5._

A table of known identifiers per **kind**. A kind registers a normalizer (how a candidate token is
cleaned and keyed), the **sources** that add and remove its entries, the candidates an entry yields,
and its default open command. Lookup of a candidate token returns zero, one or many targets in time
independent of the number of entries: a hash lookup on the normalized token for exact kinds, and a
prefix structure for abbreviated forms (short commit hashes, short session ids).

| Kind                          | Entries come from                                                                                                                   |
| ----------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| file                          | the workspace file index at the viewed snapshot (walk honoring VCS and Agent Harbor ignore rules, cached per `(session, snapshot)`) |
| milestone, issue, requirement | the workspace's milestone files, `issues/` folders and spec headings (`<NS>-AREQ<n>`), kept current as they change                  |
| commit                        | the session repository's commits; a short form must be at least the minimum length and match at least one commit                    |
| session                       | the sessions the viewer may see: ids, short ids, names and handles ([Session-Handles.md](Session-Handles.md)), from the broker      |
| URL                           | recognized by shape (`http`/`https`), resolved when it parses                                                                       |

A new source or kind adds registry code only; the stage and the clients do not change.

### The annotation stage

_Serves: CLK-AREQ5, CLK-AREQ6, CLK-AREQ9._

The recorder already owns both inputs and writes both into the AHR that every viewer replays: the PTY
stream with its vt100 `TerminalState` (the live screen) and the fused `RecAgentEvent` stream (thoughts,
messages, tool results; [AHR-Event-Fusion.md](AHR-Event-Fusion.md)). The stage runs at that
boundary, on the **changed rows of the vt100 grid** and on the **text of every outgoing session
event**, looks candidate tokens up in the registry and emits spans. The grid is known at all times
(inherent to how Agent Harbor works, like a multiplexer), so the stage is correct under scrolling,
redrawing, clearing, resizing and screen switches by construction: it keeps the spans in step with the
grid, adding spans for rows that changed and retracting those of rows that scrolled away or were
overwritten (CLK-AREQ6). Because no client contains recognition, a remote WebUI needs no copy of any
registry source.

Candidate tokens are normalized first: surrounding punctuation, quotes and OSC-8 wrappers are
stripped, `~` expanded, `.`/`..` collapsed, and a trailing location suffix (`:line`, `:line:col`,
`(line)`, `(line-range)`, `#Lline`) split off. Obvious non-identifiers (URL schemes in a path position,
flags like `--foo`) are skipped. A token is bounded: the characters around it cannot continue it, so
a token is never carved out of a longer word.

**File kind resolution.** For a path token: an absolute path inside the workspace root is the target if
it exists at the viewed snapshot. For a relative or bare token, `candidates = index[basename]`, filtered
to those ending in the cited directory components, then ranked: files under the agent's cwd first, then
session-modified, then shortest path, then most recently modified. Zero candidates is no span, one a
direct link, many a link whose entry lists all candidates. Resolution is deterministic for a given
snapshot and token, independent of index build order.

### Source-map format

_Serves: CLK-AREQ6, CLK-AREQ9._

A map entry is a `(kind, span, targets)` triple:

- **span** locates the mark in the content's own coordinates: for **event text** a character range
  `[start, end)` in the event's text field; for the **terminal grid** a (line index, column
  start/end) range in the vt100 grid together with the `anchor_byte` PTY offset of the content it
  was made from, so a client that reconstructs the grid places the mark at the right cells.
- **kind** selects the style and the default open command.
- **targets**: one or more kind-specific targets (for a file `{ path, exists, is_dir,
modified_in_session, line?, col? }`; for a commit its hash and repository; for a session its id).

### Transport

_Serves: CLK-AREQ4, CLK-AREQ9._

Spans are ordinary **session events** (`SessionEvent::LinkSpans`), persisted as AHR `RecAgentEvent`
records and delivered over the existing session-event stream (`GET /api/v1/sessions/{id}/events`,
paginated and live, with `reconstruct_session_events` read-back). No new PTY frame kind is added and no
separate link file is written. Replaying a recording reproduces both the native TUI and its marks.
A `link_spans` event's Unix timestamp is a decimal JSON string (it can carry nanoseconds beyond
JavaScript's exact integer range); readers accept the historical JSON-number form.

`POST /api/v1/sessions/{id}/resolve-path` (`{ token, line?, col?, at_snapshot?, cwd? }` →
`{ candidates, resolution }`, contract in [REST-Service/API.md](REST-Service/API.md)) answers ad-hoc
lookups, such as text a user selects by hand; the broker forwards it to the executor that owns the
registry. File bodies and diffs for the sidebar come from
`GET /api/v1/sessions/{id}/files/content/*path` and `GET /api/v1/sessions/{id}/diff/*path`.

### Client rendering and hit-testing

_Serves: CLK-AREQ3, CLK-AREQ4, CLK-AREQ6._

"Given the span map and a pointer position, is there a mark here and what are its targets?" is
implemented twice, in Rust (the TUI viewers) and TypeScript (the WebUI DOM and the xterm.js terminal),
against the shared source-map contract. A cross-language conformance suite runs the same fixture maps
and positions through both and asserts identical results. Compiling the Rust implementation to
WebAssembly is an alternative, to be adopted only if measured cheaper than the conformance suite.

- **WebUI activity text**: spans become link nodes before the content is displayed.
- **TUI viewers**: spans draw the marks in the kind's style and register `OpenFileLink`-style hit
  zones in the `HitTestRegistry`, positioned with the viewer's current scroll offset and the same
  span→(line, col) mapping the shared hit-test uses.
- **WebUI xterm.js terminal**: a link provider offers the stage's spans as links and places them on
  the viewer's own grid, which may wrap lines differently from the recorder's; nothing is written into
  the byte stream.

### Marking style

_Serves: CLK-AREQ3._

One **style table** with an entry per kind (color and decoration, plus hover and focus emphasis) is
the only source of marking style. The Rust viewers and the WebUI both read it, each adapting only
what its medium cannot render.

## Opening

_Serves: CLK-AREQ7._

Each kind has an **open command**: a template with the kind's placeholders (for a file `{file}`,
`{line}`, `{col}`; for a commit `{commit}` and `{repo}`; for a session `{session}`; for a URL `{url}`),
a default per kind (an editor derived from `editor` for files, a diff viewer for commits, a pager for
documents, `ah session view {session}` for sessions, the platform opener for URLs) and a configuration
key per kind ([Configuration](#configuration)). Commands are independent of one another: assigning one
kind a command changes no other. The command runs in a view opened through the
[split routine](#split-routine) (placement `side-split`, the default), as a new multiplexer window
(`new-window`), or as a full-screen view of the built-in multiplexer (`full-screen`). A command that
reaches an editor server (`nvim --server … --remote`, `emacsclient`, `code -g`) opens in an existing
editor instance, and falls back to the default placement when none is reachable.

Backend selection honors the `terminal-multiplexer` key (`tmux` | `zellij` | `ah` | …;
[Configuration.md](Configuration.md)). When Agent Harbor was launched under an external multiplexer,
that multiplexer is used regardless of the key, so views land in the user's real session.

## Split routine

_Serves: CLK-AREQ8._

One routine opens every view beside the session (CLK-AREQ8). It decides the backend: under an outer
multiplexer that can split it uses that multiplexer's `split_pane` through the `Multiplexer`
trait; otherwise it composes `ah-mux-ah`'s building blocks (its pane and terminal types, split
tree and render helpers) inside the viewer's own surface. Layout: the anchor pane keeps half of the
window and is never split twice; the first view takes the other half as one side split; later views
subdivide that side split, vertically or horizontally per `session-viewer.side-split-direction`
(`auto` by default, which follows the window's shape). Panes the routine opens carry a marker so the
next request and closing find them; closing the last view gives the anchor the whole window again.
The consumers are the open commands above, the tool-execution follower panes
(`show-sandbox-execution`), the diff viewer, terminal views and the status-bar view switcher's views.
No consumer splits a multiplexer itself.

Besides splits, the same building blocks provide the **full-screen view** (an `ah-mux-ah` window with
the session continuing underneath) and the **popup / floating overlay** (disambiguation, the
status-bar sub-menu), drawn internally on top of the viewer's own surface, whether the viewer runs
directly in a terminal or as one pane of an outer multiplexer; it never composites over an outer
multiplexer ([ah-agent-record.md](ah-agent-record.md) §6.0.4).

### Status-bar view switcher

The status bar carries a **view switcher** (`session-viewer.view-switcher`) that shows the displayed
view, lets the user move between the session's primary views (native TUI, Agent Activity) and opened
views by a keyboard shortcut or a click that opens a sub-menu popup, and drops a view when it is
closed. With no extra view open it is the native ⇄ Activity toggle.

## Disambiguation

_Serves: CLK-AREQ2._

When a mark carries more than one target, the candidates are already in the map (no round-trip):

- **TUI**: an `ah-mux-ah` overlay popup lists them in ranked order; arrow keys +
  `keys:activate-current-item` select, `keys:dismiss-overlay` cancels. Selecting opens per the kind's
  open command.
- **WebUI**: a popover menu anchored to the mark lists them; click or keyboard selects; Escape
  dismisses.

## Configuration

| Key                                   | Values                                    | Default              | Meaning                                                                                                |
| ------------------------------------- | ----------------------------------------- | -------------------- | ------------------------------------------------------------------------------------------------------ |
| `editor`                              | program name/path                         | platform `$EDITOR`   | Editor program; the default file command derives from it                                               |
| `open.<kind>.command`                 | command template                          | per-kind default     | What runs to open a `<kind>` (`file`, `commit`, `milestone`, `issue`, `requirement`, `session`, `url`) |
| `open.<kind>.placement`               | `side-split`, `new-window`, `full-screen` | `side-split`         | Where it opens                                                                                         |
| `session-viewer.side-split-direction` | `horizontal`, `vertical`, `auto`          | `default-split-mode` | Direction of the side split's subdivisions (reuses the dashboard `SplitMode` values)                   |
| `session-viewer.view-switcher`        | `on`, `off`                               | `on`                 | Status-bar switcher between session views and opened views                                             |
| `session-viewer.click-to-open`        | `on`, `off`                               | `on`                 | Master toggle for marks and clicks in the terminal viewer                                              |

All keys follow the standard configuration precedence and origin tracking in
[Configuration.md](Configuration.md).

## Testing

Follow [Designing-Automated-Tests.md](../docs/contributors/Designing-Automated-Tests.md) (lowest layer
first, plus a higher-layer test at the user boundary):

- **Registry**: zero/one/many lookups per kind, source additions and removals visible to the next
  lookup, a benchmark showing lookup time independent of registry size and a scan budget for a full
  screen.
- **Resolver and annotation unit tests**: absolute, cwd-relative, partial relative with prefix filter,
  bare filename with several candidates, `:line:col` suffixes, `..`/`.` normalization, snapshot-scoped
  results, ranking, non-identifier rejection (URLs in path position, flags, hex words that are no
  commit), long and short commits, ambiguous short hashes, ids/names/handles, URL boundaries; the same
  text as PTY output and as an event yields the same marks.
- **Live-screen tests** (CLK-AREQ6): a scripted agent that scrolls, redraws in place, clears, resizes and
  switches screens, with marks and a click asserted against the screen after every step, through a real
  PTY.
- **Hit-test unit tests** in both implementations plus the cross-language conformance suite.
- **Split routine tests**: layout arithmetic; the same open sequence under real tmux, real zellij and
  the built-in multiplexer leaves the anchor's size unchanged; no consumer splits directly.
- **Style test**: both viewers read the same style table.
- **Real-agent E2E (highest layer)**: real agents (LLM mocked through the LLM API Proxy) driven through
  scenario files (`tests/scenarios/`) in `tests/e2e-tests/acp-client-runs-scenario/`, the real viewer
  driven with `tui-testing` (`crates/tui-testing`, see
  [Testing-External-TUI-Programs.md](Testing-External-TUI-Programs.md)) using mouse move, hover and
  content-addressed clicking (`find_text`, `click_text`), and Playwright for the WebUI. The **same
  scenario file** is asserted on every surface: native-TUI view, Agent Activity view, WebUI timeline,
  WebUI terminal, and the resulting open. Run as a matrix across the supported agents.

## References

- [Executor-Enrollment.md](Executor-Enrollment.md) — the executor role
- [Auto-Daemonization.md](Auto-Daemonization.md) — the local daemon / broker role
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) — the recorder's event pipeline the stage sits in
- `crates/ah-recorder/` — passthrough recorder and vt100 `TerminalState`
- `crates/ah-tui/src/viewer.rs` — `HitTestRegistry` mouse-click seam
- `crates/ah-mux-ah/src/lib.rs` — the built-in multiplexer
- `crates/ah-cli/src/editor_mux.rs` — external multiplexer dispatch
- `crates/ah-rest-server/src/handlers/sessions.rs` — broker endpoints
- `crates/ah-agents/src/output_matchers/text_utils.rs` — ANSI/OSC-8 stripping utilities the stage reuses
