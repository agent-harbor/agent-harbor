# Clickable Identifiers — Turning Agent Harbor's Unique Identifiers into Links

**Status:** Authoritative requirements approved by the developer; the design below serves them.
**Audience:** TUI/CLI developers, WebUI developers, REST/daemon owners
**Related:** [ah-agent-record.md](ah-agent-record.md) (SessionViewer UI),
[AHR-Event-Fusion.md](AHR-Event-Fusion.md) (the recorder's event pipeline),
[Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md),
[WebUI-PRD.md](WebUI-PRD.md) (Task Details page),
[WebUI-Terminal-Links.md](WebUI-Terminal-Links.md) (what a click, hover and key do in the WebUI terminal),
[Session-Handles.md](Session-Handles.md), [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md),
[Terminal-Multiplexers/tmux.md](Terminal-Multiplexers/tmux.md),
[Terminal-Multiplexers/TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md),
[Configuration.md](Configuration.md), [Auto-Daemonization.md](Auto-Daemonization.md),
[Milestones-Files.md](../ah-lib/specs/Milestones-Files.md), [Issue-Files.md](../ah-lib/specs/Issue-Files.md)

## Summary

Agents and people constantly print identifiers: file paths, milestone and issue IDs, authoritative
requirement IDs, git commits, session IDs, URLs, and the terms the glossary defines. This spec defines one behavior shared by the terminal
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
  terminal makes and must keep making;
- **glossary terms**: the terms (and their listed aliases) that the project glossary defines. They
  are marked like the other kinds and, in addition, explain themselves on hover
  ([CLK-AREQ10](#clk-areq10-a-glossary-term-shows-its-definition-on-hover-after-a-short-delay-and-at-once-on-a-click)).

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

**Full-screen scan budget** (soft, set by measurement): annotating a full 200x60 screen of agent
output against a registry of 100 000 paths, 10 000 milestone, issue and requirement ids, 1 000 000
commits and 10 000 sessions takes at most **1 ms**. Measured 2026-11-16: 157–158 µs on an optimized
build and 178–196 µs on the test build of `just test-rust-package ah-identifiers`, on an Intel Core
i9-13900K, best of 50 runs (`crates/ah-identifiers/benches/annotate_screen.rs`,
[Measurements](#measurements)).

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

### CLK-AREQ10: A glossary term shows its definition on hover after a short delay, and at once on a click

A glossary term is highlighted wherever it appears, in the same marking mechanism as every other
kind, and holding the pointer over it for a short, configurable delay shows a tooltip with the
term's definition. Moving the pointer away dismisses the tooltip, and a pointer that passes over
the term without resting shows none. A click on the term shows the tooltip at once, with no delay. The glossary is a data file with an enforced schema, so what
the registry loads from it, and what a tooltip shows, is checked by a tool rather than by reading.
_Why:_ a reader meeting a project term in a session should not have to leave the session to learn
what it means. _Observed:_ per surface, a scenario prints a term, a hover shorter than the delay
shows nothing and a hover that rests for the delay shows the definition, and a click shows it immediately; a malformed glossary file
fails the schema check.

## Key implementation files and integration tests

Implementation: `crates/ah-identifiers/` (the registry, the kinds, the candidate-token scanner and
the annotation routine; `src/registry.rs`, `src/hex_prefix.rs`, `src/exact.rs`, `src/token.rs`,
`src/annotate.rs`,
`src/miss.rs`, `src/sources/`; `marking-styles.json` later),
`crates/ah-recorder/src/annotation_stage.rs`, `pty.rs`, `passthrough_recorder.rs` and `format.rs` (the
annotation stage and the recorded spans), `crates/ah-rest-api-contract/src/link_map.rs` and
`webui/shared/src/lib/hit-test.ts` (the two hit-test implementations),
`crates/ah-tui/src/click_to_open.rs`, `switchable.rs` and `compositor.rs` (open decision, marks, hit
zones, built-in views), `crates/ah-tui/src/view_model/event_text_marks.rs` and
`view/agent_session_view.rs` (the Agent Activity view's marks on event text), `crates/ah-mux-ah/src/` (the side-split layout planner and the built-in
multiplexer), `crates/ah-tui-multiplexer/src/` (the split routine over an outer multiplexer),
`crates/ah-cli/src/editor_mux.rs` (`ah editor-mux`), `webui/shared/src/lib/terminal-links.ts`,
`terminal-buffer-text.ts`, `webui/app/src/lib/terminal-smart-links.ts`,
`webui/shared/src/components/task-details/LinkifiedText.tsx` and `webui/app/src/lib/file-link-opener.ts`
(WebUI rendering and opening).
Benchmarks and measurements: `crates/ah-identifiers/benches/registry_lookup.rs`, `annotate_screen.rs`,
`crates/ah-recorder/benches/annotation_cost.rs`.
Integration tests: `crates/ah-tui/tests/click_to_open.rs`, `e2e_click_to_open.rs`,
`e2e_marks_follow_screen.rs`, `crates/ah-rest-api-contract/tests/hit_test.rs` (cross-language
conformance), `crates/ah-recorder/tests/annotation_stage.rs`, `link_spans_persist.rs`,
`single_recognition_point.rs`, `crates/ah-identifiers/tests/`, `crates/ah-cli/tests/split_routine_tmux.rs`,
`crates/ah-cli/tests/spec_areq_coverage.rs` (every design section below serves a requirement, every
requirement is served), `tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs`
and the Playwright tests under `webui/e2e-tests/`.

## User-facing behavior

_Serves: CLK-AREQ1, CLK-AREQ3, CLK-AREQ4, CLK-AREQ7._

### Terminal (SessionViewer)

_Serves: CLK-AREQ1, CLK-AREQ3, CLK-AREQ4, CLK-AREQ7._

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

_Serves: CLK-AREQ1, CLK-AREQ3, CLK-AREQ4, CLK-AREQ7._

- Marked identifiers in the activity timeline (thought text, tool output,
  `EDITED`/`READ`/`DELETED` cards, native-output blocks) and in the live terminal panel render as
  links in the shared style. What a click, a hover and the keyboard do in the terminal panel is
  specified in [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md), placed on the stage's spans as
  [The WebUI terminal panel](#the-webui-terminal-panel) describes.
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
  clients and persists them to the AHR. It recognizes nothing. It is a **source** of the registry
  for what it owns (the sessions), and it withholds from each viewer the session targets that viewer
  may not see ([Transport](#transport)).
- **Client** — the TUI viewer or the WebUI. Renders the marks, hit-tests the pointer, opens targets.

### Where the one filter sits

_Serves: CLK-AREQ5, CLK-AREQ9._

The filter is the recorder's annotation stage, at the point where the recorder writes the AHR: after
its vt100 model (`TerminalState::process_data`) has taken a PTY chunk, and where it writes each
`RecAgentEvent` (thoughts, messages, tool results). Nothing else recognizes identifiers: `ah serve`
relays the stage's batches and recognizes nothing at its forwarding seam, the viewers render the
spans they receive, and the WebUI terminal takes its links from the stage's spans. The stage reads
the grid rather than scanning the raw PTY byte stream, because a byte-stream scanner sees only `\r`
and `\n` and so misplaces marks when a TUI redraws by cursor addressing. The filter sits in the
recorder for these reasons:

- The recorder is the only process that holds all three inputs: the grid as displayed, the event
  text, and the workspace the registry is built from. A broker or a client would need a copy of
  every registry source, which a remote WebUI cannot have.
- It is cheap there. Measured on the recorder ([Measurements](#measurements)), annotating the
  changed lines adds 0.7–15 µs per PTY chunk with the line cache of
  [The annotation stage](#the-annotation-stage), against 16–599 µs the vt100 model already spends
  on the same chunk, and 26–28 µs (2.3 KiB thought) to 118–121 µs (9 KiB tool result) per event.
- Recording the spans in the AHR makes replay, every viewer and every later reader receive the same
  marks (CLK-AREQ9, parity by construction).

**Command output a broker turns into events.** A session that `ah serve` launches with command
tracing reports its agent's commands to a command-trace bridge in `ah serve`, which turns each traced
command's start, output chunk and end into a `Log` session event that it stores and streams. The
recorder's own command-trace bridge sits in front of it: the shim in the agent's commands reports to
the recorder, and the recorder relays every request upstream, in order. So the recorder sees the same
requests, makes the same `Log` event from each with the conversion `ah serve` uses
(`ah_core::command_trace_log_event`), annotates its text and writes only the batches, to the AHR and
to the session's event stream. `ah serve` keeps making the events and recognizes nothing; the batches
name their event as every event-text batch does.

**When tracing fails.** A tracing outage never blocks or fails the agent's command, and never changes
what the command prints. The recorder's bridge takes each request from the shim, answers it, and
only queues the notifications (command start, output chunk, end, file write) for the upstream
bridge; nothing the shim waits on depends on the upstream bridge.

- **The upstream bridge is unreachable** (no listener at its socket, or a refused connection): the
  relay connects when it has a notification to send. A notification whose connection fails is
  dropped; the first failure is logged, and the next notification tries to connect again. The
  recorder's own events and marks are unaffected. Test:
  `test_relay_to_an_unreachable_upstream_never_holds_the_shim`
  (`crates/ah-agents/src/command_trace_bridge.rs`).
- **The upstream bridge is slow or stalled**: the relay writes over one connection, one
  notification after another, so what reaches `ah serve` is in the order the shim sent it, with
  nothing reordered or coalesced. While a write waits, later notifications queue, at most 1024 of
  them. A notification that finds the queue full is dropped, and the first such drop is logged as a
  warning, once for the recorder's lifetime. A connection attempt or a notification's write that
  takes longer than **5 seconds** fails: the notification and the connection are dropped (the
  first such stall is logged), and the next notification connects again, so a bridge that stalls
  loses what came during the stall, not the rest of the session. The shim and the agent's command
  run on at full speed throughout. Tests: `test_relay_delivers_every_notification_in_order`,
  `test_relay_to_a_stalled_upstream_never_holds_the_shim_and_drops_past_its_bound` and
  `test_relay_drops_a_stalled_connection_at_its_deadline_and_reconnects`
  (`crates/ah-agents/src/command_trace_bridge.rs`).
- **The recorder exits while a command runs**: the notifications still queued for the upstream
  bridge are lost, so `ah serve` may see a command start with no end. The shim's sends to the
  recorder's closed socket fail without raising `SIGPIPE` in the command (Linux sends with
  `MSG_NOSIGNAL`; macOS sets `SO_NOSIGPIPE` on the connection). A failed send drops the shim's
  connection, and its next event connects again, which fails fast while nothing listens. The shim
  reports the first failed send, and the first failed connection, once per process in its own log
  (written only when `AH_CMDTRACE_LOG` asks for it), never on the command's output: the command's
  standard output and standard error are byte-identical to an untraced run. Whether the command
  itself outlives the recorder is the PTY's business: the recorder's exit hangs up the agent's
  terminal. Tests: `a_write_to_a_closed_trace_connection_never_raises_sigpipe`
  (`crates/ah-command-trace-client/src/io_trait.rs`),
  `a_signal_path_write_to_a_closed_trace_connection_never_raises_sigpipe`
  (`crates/ah-command-trace-shim/src/signal_safe.rs`) and
  `a_traced_command_keeps_its_output_when_its_bridge_goes_away`
  (`crates/ah-command-trace-e2e-tests/tests/shim_bridge_loss.rs`).
- **The recorder's own annotation of relayed output** reads the same notifications from a bounded
  in-process channel (1024 events). An annotation that falls further behind skips the oldest
  output, which is then unmarked, and logs how much it skipped; the relay and the shim never wait
  for it. Test: `test_relayed_command_output_annotation_skips_what_falls_past_its_bound`
  (`crates/ah-tui/src/record/native_event_annotation_tests.rs`).

### The registry

_Serves: CLK-AREQ2, CLK-AREQ5._

A table of known identifiers per **kind**. A kind registers a normalizer (how a candidate token is
cleaned and keyed), the **sources** that add and remove its entries, the candidates an entry yields,
and its default open command. Lookup of a candidate token returns zero, one or many targets in time
independent of the number of entries. Each kind's index is a hash table probed a fixed number of
times per token:

| Kind                          | Index (`crates/ah-identifiers`)                                                                                                                                                  |
| ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| file                          | two exact-key tables: full workspace-relative path → file, and **every component suffix** of every path (`lib.rs`, `src/lib.rs`, `crates/a/src/lib.rs`) → the files ending in it |
| milestone, issue, requirement | one exact-key table per kind: identifier → its definitions                                                                                                                       |
| commit                        | a hashed fixed-length prefix: each object name filed under its first 7 hex digits, the bucket then compared digit by digit                                                       |
| session                       | the same prefix structure on the id's first 8 hex digits, and an exact-key table of the name and handle spellings that link                                                      |
| URL                           | none: recognized by shape                                                                                                                                                        |
| glossary term                 | one exact-key table of the case-folded spellings of every term and alias, probed once per word run of up to the longest term's word count (a fixed number per token start)       |

The component-suffix table is what keeps a cited relative path at one probe. Looking the basename up
and filtering its files by the cited directories, as a basename index does, costs time proportional
to the number of files sharing the basename (a workspace has hundreds of `lib.rs` and `Cargo.toml`),
which grows with the workspace. The suffix table stores about as many keys as the paths have
components (100 000 paths of depth 5 are 500 000 keys).

The hashed prefix is chosen over a sorted array by measurement: per abbreviated-commit token, the
hashed prefix took 14–50 ns from 10³ to 10⁷ commits, a binary search over a sorted array 95–360 ns,
growing with its depth. A bucket holds on average `n / 16^7` entries (0.004 for a
million commits), so it is checked in constant expected time. Hashing uses a keyed, per-process
seeded hash (aHash), so text an agent prints cannot be crafted to collide.

A new source or kind adds registry code only; the stage and the clients do not change.

#### Kind precedence

_Serves: CLK-AREQ2._

A token is offered to the kinds in this order, and the first kind that knows it marks it: URL,
session name or held handle, file, requirement, milestone, issue, commit, session id, superseded
handle, glossary term. A held session handle claims its whole extent ahead of a file name its host reads as
(`mac-mini.local`), and a handle that resolves only to the session that held it last comes after
every other kind, as TLINK-AREQ9 requires, so `Cargo.toml:dependencies` stays a file. The other
kinds' shapes barely overlap (a path has a `/` or an extension, a requirement id ends in
`-AREQ<n>`, a milestone id is uppercase, a commit or session id is hex digits), and where two could
match, the more specific shape goes first, so the order never hides an identifier that only a later
kind knows.

#### Ambiguity and short forms per kind

_Serves: CLK-AREQ2._

- **Milestone** ids are unique within one milestone file only
  ([Milestones-Files.md](../ah-lib/specs/Milestones-Files.md)), so a bare `M6` names every
  milestone file of the workspace that defines it, and the mark carries all of them, ranked the
  session's repository first, then the plan the session works on.
- **Issue** ids are the issue file's stem (`2026-09-26-review-run-hangs-…`), unique within a
  repository's `issues/` folder; several repositories of a workspace can each have one.
- **Requirement** ids `<NS>-AREQ<n>` are unique within a repository
  ([Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md), rule 1), so they are
  ambiguous only across the repositories of a workspace.
- **Commits** are recognized from **7 hex digits**, the shortest abbreviation git prints by default
  (`core.abbrev`, `git log --oneline`), up to the full 40 (SHA-1) or 64 (SHA-256). A shorter prefix
  is never looked up. A hex word is marked only when it is a prefix of a commit of the session's
  repository; a short form that is the prefix of several commits names all of them. With a million
  commits, a random 7-digit hex word is the prefix of a commit with probability
  1 000 000 / 16⁷ ≈ 0.4 %, the rate at which a hex word that is not meant as a commit gets marked.
- **Session ids** are recognized in full (canonical `8-4-4-4-12` hex, any case, with the child
  suffix `<uuid>.<suffix>` of `ah review`) and as short ids of at least **8** hex digits, the length
  `ah session list` prints, whose `-` sit where the canonical form has them (TLINK-AREQ1). A prefix
  that names several sessions offers all of them, as CLK-AREQ2 requires of a short hash.
- **Session names and handles** link in the spellings TLINK-AREQ1 and TLINK-AREQ9 give
  (`<qualifier>:<name>` with the qualifier compared case-insensitively, `@<name>`, a bare name that
  holds `@`, `@<label>` and `<host>:<label>`), because those are the spellings agents and managers
  quote. Which spellings a session gets, and the superseded and ambiguous answers of
  [Session-Handles.md](Session-Handles.md) SH-AREQ5 and SH-AREQ7, are decided by the session source
  when it registers the session, so the stage only looks spellings up. A handle that several live
  sessions answer to is not a link (TLINK-AREQ9, rule 3).

### Registry sources

_Serves: CLK-AREQ2, CLK-AREQ5, CLK-AREQ6._

Every source runs on the executor beside the stage, adds and removes entries, and bumps the
registry's **generation** on each change.

| Source          | Entries                                                    | Initial load                                                                                         | Kept current by                                                                                                                                                                                                                                                                             |
| --------------- | ---------------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| file index      | workspace files at the viewed snapshot                     | a walk of the workspace honoring VCS and Agent Harbor ignore rules, cached per `(session, snapshot)` | the recorder's filesystem change events for the workspace (the file edits and diffs among the session events it records); a full-path citation (absolute, `./`, `../`, `~/`) that misses is checked with one `stat` before it is declared inert, so a file the agent just created is marked |
| milestone files | `** <ID>:` headings of `*.milestones.org` and `*.plan.org` | a scan of the workspace's milestone files                                                            | re-parsing a milestone file when the file index reports it changed                                                                                                                                                                                                                          |
| issue folders   | the stems of `issues/*.org` / `*.md`                       | the file index's `issues/` entries                                                                   | the file index (an added or deleted issue file is an added or removed issue)                                                                                                                                                                                                                |
| spec headings   | `### <NS>-AREQ<n>:` headings of Markdown specs             | a scan of the workspace's spec files                                                                 | re-parsing a spec when the file index reports it changed                                                                                                                                                                                                                                    |
| commits         | object names of the session repository's commits           | `git rev-list --all` at session start                                                                | the repository's ref changes (a commit, fetch, rebase or branch deletion re-reads the reachable set; unreachable commits are removed)                                                                                                                                                       |
| session store   | ids, names and handle spellings of the sessions in scope   | the broker's session list for the principal the session runs as                                      | the broker's session events: a session started, ended, renamed (SH-AREQ8) or its handle moved (SH-AREQ5)                                                                                                                                                                                    |
| glossary        | the terms and aliases of `specs/Glossary.org`              | parsing the glossary file at the viewed snapshot                                                     | re-parsing the file when the file index reports it changed                                                                                                                                                                                                                                  |

**A source changing while a session runs.** An added entry is marked in text already shown as well
as in text shown later, because agents commonly name a file in a thought and then create it
(CLK-AREQ1), and marks must match what is displayed now (CLK-AREQ6):

- **On screen**, the stage re-annotates the logical lines on screen when the generation changes (a
  full screen is within the CLK-AREQ5 budget).
- **Event text and lines that left the screen** are reached through the stage's **miss table**:
  each candidate token of annotated text that resolved to nothing, but has the shape of some kind's
  key, is filed under the key it was looked up by (for a hex token, its first 7 digits as a commit
  and its first 8 as a session id), with where it occurred: the annotated event's timestamp, or the
  logical line's text, and the token's character range there. When a source adds an entry, the
  stage probes the miss table with each key the entry registers (for a file its full path and each
  component suffix; for a milestone, issue or requirement its id; for a commit or session id its
  first 7 or 8 hex digits; for a session each spelling). Each hit whose token now resolves to the
  entry leaves the table and yields a span set: for a line text, the stage annotates that text again
  and emits its whole span set, which replaces the one emitted for the text before; for an event, a
  span set of the marks the event gained, which viewers add to that event's marks. An addition
  therefore costs one probe per key it registers plus, per hit, the annotation of one line or one
  mark, whatever the session's length and the registry's size.
- The miss table is bounded to 16 MiB of keys and locations, so a long session cannot grow the
  recorder's memory without limit. When an insertion would exceed the bound, the oldest entries are
  dropped first, and an identifier registered after that is not marked in the text they came from.

A removed entry is **retracted**: the stage emits a retraction naming the removed targets, and
every viewer drops the targets it names from the marks it shows, a mark left with no target
included, in event text already displayed as well as on the terminal. A retraction is an
`IdentifierSpans` batch with no spans, no line text and no event timestamp, which applies to the
marks of both sources.

### The annotation stage

_Serves: CLK-AREQ5, CLK-AREQ6, CLK-AREQ9._

The recorder already owns both inputs and writes both into the AHR that every viewer replays: the PTY
stream with its vt100 `TerminalState` (the live screen) and the fused `RecAgentEvent` stream (thoughts,
messages, tool results; [AHR-Event-Fusion.md](AHR-Event-Fusion.md)). The stage runs at that
boundary. A recording that keeps no terminal model for a viewer (the headless `PassthroughRecorder`)
keeps one for the stage. The text the stage annotates is a thought's text, a message's or an
error's, and a tool result's output. It annotates the **text of every outgoing session event** when the event is written, and
the **logical lines of the vt100 grid that changed**: after a PTY chunk, it reads the visible rows,
finds the rows whose text differs from the last run, joins each changed row with the rows it
soft-wraps into (vt100 `row_wrapped`) into its logical line, and annotates each changed logical line
with the same routine (`ah_identifiers::annotate_line`) it uses for event text. Tokens of either
source that resolve to nothing go into the miss table of [Registry sources](#registry-sources), so a
later addition to the registry reaches them.

- **Coalescing.** The stage runs after a chunk when it has not run in the last 16 ms, and otherwise
  once at the end of that interval. Reading and comparing the 60 visible rows costs 55–68 µs per
  run whatever the chunk's size, more than three times the vt100 model's cost for a typical 438-byte
  redraw chunk ([Measurements](#measurements)), and no viewer renders faster than a frame. Marks are
  keyed by the text they mark ([Source-map format](#source-map-format)), so a line that is displayed
  before its marks arrive is shown unmarked for at most that interval, never with another line's
  marks.
- **Line cache.** A logical line whose exact text was already annotated in the current registry
  generation is not annotated again: its marks are known and keyed by its text. Scrolling moves
  lines without changing their text, and TUIs redraw the same status rows, so the cache cuts the
  per-chunk annotation cost by an order of magnitude (152 µs to 13 µs on scrolling output). The
  cache is bounded to 4 MiB of line text and marks, the oldest lines dropped first, because it only
  saves work and a long session would otherwise grow it with every distinct line it ever showed: a
  dropped line that is shown again is annotated again and its span set emitted again. 4 MiB holds
  more than three hundred full 200x60 screens of text, many times the lines a TUI redraws or a viewer
  scrolls back to while they are still on screen or in its scrollback.
- **Per row.** The stage remembers, for each visible row, the text of the line it last emitted there
  and the registry generation, and annotates and emits a line only when one of them differs, so a
  line that scrolled up within the grid's absolute rows is not emitted again.

The grid is known at all times (inherent to how Agent Harbor works, like a multiplexer), so the
stage is correct under scrolling, redrawing, clearing, resizing and screen switches by construction:
every line it annotates is a line of the grid as it is, and every mark is tied to the exact text it
was made for (CLK-AREQ6). Because no client contains recognition, a remote WebUI needs no copy of
any registry source.

Candidate tokens are normalized first: surrounding punctuation, quotes and OSC-8 wrappers are
stripped, `~` expanded, `.`/`..` collapsed, and a trailing location suffix (`:line`, `:line:col`,
`(line)`, `(line-range)`, `#Lline`) split off. Obvious non-identifiers (URL schemes in a path position,
flags like `--foo`) are skipped. A token is bounded: the characters around it cannot continue it, so
a token is never carved out of a longer word. Brackets, quotes, `=`, `,`, `;` and `|` separate tokens
inside a word (`Read(src/lib.rs)`, `--manifest-path=crates/x/Cargo.toml`), except inside a URL.

**File kind resolution.** For a path token: an absolute (or `~/`) path inside the workspace root is
looked up by its full relative path, as is a `./` or `../` path joined to the agent's cwd. Any other
relative or bare token is looked up in the component-suffix table, which yields exactly the files
ending in the cited components; a token with an `a/` or `b/` diff-header prefix that names nothing
is looked up again without it. The candidates are then ranked: files under the agent's cwd first,
then session-modified, then shortest path, then most recently modified, then by path. Zero
candidates is no span, one a direct link, many a link whose entry lists all candidates. Resolution
is deterministic for a given snapshot and token, independent of index build order.

### Source-map format

_Serves: CLK-AREQ6, CLK-AREQ9._

A map entry is a `(kind, span, targets)` triple:

- **span** locates the mark in the content's own coordinates: for **event text** a character range
  `[start, end)` in the event's text field; for the **terminal grid** the **text of the logical line**
  the mark is on, with the character range `[start, end)` in that text.
- **kind** selects the style and the default open command.
- **targets**: one or more kind-specific targets (for a file `{ path, exists, is_dir,
modified_in_session, line?, col? }`; for a commit its hash and repository; for a session its id,
  display handle and short id; for a glossary term the term, its definition text and its
  anchor), each with a **target key** (`<kind>:<id>`, the id being the path, the commit's
  object name, the session id, for a milestone, issue or requirement the file that defines it
  and its identifier, `<file>#<identifier>`, since one identifier can be defined in several
  files, or for a glossary term its anchor) that a retraction names.

**On the wire** the map extends the file kind's contract (`crates/ah-rest-api-contract/src/link_map.rs`,
`SessionEvent::LinkSpans`). `SessionEvent` crosses process boundaries as an SSZ union whose shipped
variants keep their layout, and a change that needs a new field adds a new variant
([Session-Events.md](Session-Events.md) § "Wire compatibility of the SSZ union", rules 1 and 2,
pinned by `crates/ah-rest-api-contract/tests/session_event_wire_golden.rs`). So `LinkSpans` keeps
its layout and meaning, and the extension is a variant appended to the union,
`SessionEvent::IdentifierSpans`:

| Level  | Kept from `LinkSpans`, same name and meaning                                                                       | Added                                                                                                                                                                                                           |
| ------ | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| batch  | `source` (`SPAN_ACTIVITY` event text, `SPAN_TERMINAL` grid), `spans`, `timestamp` (Unix ns, a decimal JSON string) | `line_text` (grid: the logical line's text, which every span of the batch is on); `event_timestamp` (event text: the `timestamp` of the event the spans annotate); `retracted` (target keys the batch retracts) |
| span   | `kind` (the batch's `SPAN_*` value), `start`, `end`, `targets`                                                     | `id_kind` (`file`, `milestone`, `issue`, `requirement`, `commit`, `session`, `url`)                                                                                                                             |
| target | `path`, `exists`, `is_dir`, `modified_in_session`, `line`, `col`                                                   | `key` (the target key); `id` (a milestone, issue or requirement id, whose `path` and `line` are its definition); `commit` and `repo`; `session_id`, `handle` and `short_id`; `url`                              |

A grid span's `start` and `end` count characters of `line_text`, where a `LinkSpans` span counts
columns of one row; the `IdentifierSpans` span carries no `line` or `anchor_byte`, because it is
placed by text. The stage writes each batch that has file marks twice, with the same `timestamp`:
first as `LinkSpans` holding only its file marks, placed as the `LinkSpans` contract places them
(a grid mark's absolute row as `line`, its columns on that row, and the PTY byte offset of that
line's first byte as `anchor_byte`), then as `IdentifierSpans` with every mark. A reader that knows `IdentifierSpans`
drops the `LinkSpans` batch with the same `timestamp`; a broker or viewer of an earlier pin drops the
variant it cannot decode and keeps its file links (rule 3 of the same section). In the AHR,
`IdentifierSpans` records carry their own event-kind tag, because readers of the `EVENT_TAG_LINK_SPANS`
tag decode its payload as `LinkSpans`.

Three cases are written as `IdentifierSpans` only, because a `LinkSpans` reader would place them
on the wrong text: a batch for the text of an event other than a thought (a `LinkSpans` reader
attaches an activity batch to the latest thought or command card before it, which is another
event's card); a batch the miss table yields for a line that left the screen (its row may since
have been rewritten); and a batch for an event that gains marks after it was written (a `LinkSpans`
reader would attach it to the latest card). In a grid `LinkSpans` batch, a mark whose line wraps
is one span per row it covers, and a line the recorder did not see start right after a newline (a
row a TUI addressed by cursor, the second row of a wrapped line) has the `anchor_byte`
`UNKNOWN_ANCHOR_BYTE` (`u64::MAX`), which maps to no PTY byte, so a viewer places it by its
`line`. A line also has no anchor when the text its newline-line printed (the stream's text with
escape sequences, blanks and control characters removed) differs from the text the grid shows on
it: a program that redraws rows in place, addresses the cursor or scrolls by region (an agent's
TUI) puts text on grid lines that no newline of the stream corresponds to, and a guessed offset
would mark whatever line the viewer's terminal has there. Such a line is placed by the text of its
`IdentifierSpans` batch, which is the only placement that survives a terminal whose scrolling
differs from the recorder's grid (the xterm.js buffer and the recorder's vt100 grid count lines
differently under region scrolls, so `line` does not name the same row on both).

**Recorded spans without line text.** A `LinkSpans` batch with no `IdentifierSpans` batch of the
same `timestamp` (a recording made before the stage, or a stream from an earlier pin's executor) is
placed by the `LinkSpans` contract: the TUI by its absolute `line` and columns (`hit_test_terminal`),
the WebUI terminal by `anchor_byte` through the panel's anchor tracker, falling back to `line`
(`terminal-links.ts`), and an event-text batch on the latest activity event at or before its
`timestamp` (`activityEventForLinkSpans`). An `IdentifierSpans` batch of event text applies to the
event whose `timestamp` is its `event_timestamp`, adding its spans to that event's marks, which is
how a late addition to the registry reaches an event already written.

A batch for the text of a `Log` event carries that text as its `line_text`, and a reader places it
on that text without looking the event up. A `Log` event's timestamp has millisecond resolution, and
a command that prints quickly yields several output chunks, each its own `Log` event, within one
millisecond, so `event_timestamp` alone cannot tell which of them the character ranges count. A
reader keys event-text marks by the text of each line, as it keys grid marks, so a row showing that
line carries them whichever event it came from.

Character offsets count Unicode scalar values. A logical line's text is the concatenation of its
rows' cells, a wide character contributing its character once (its continuation cell contributes
nothing), blank cells inside the line read as spaces, and trailing blanks removed.

**How every viewer places a terminal mark at the right cells.** A viewer's grid may wrap lines at a
different width from the recorder's (an xterm.js panel narrower or wider than the PTY, a replay
in another window size), and its absolute line numbers then differ. Text does not: a viewer reads
its own logical lines the same way (rows joined across soft wraps; `terminal-buffer-text.ts` in the
WebUI) and applies a span set to every displayed logical line whose text **equals** the span set's
line text, mapping the character range to its own cells. So marks follow the viewer's own wrapping
and wide cells, a mark is never shown on text it was not made for (a redrawn line no longer matches
and loses its marks at once), and a mismatch, such as a line the viewer truncates, can only drop a
mark, never misplace one. Two displayed lines with the same text carry the same marks, which is
correct because marks depend only on the text and the registry. A viewer keeps the span sets of the
lines it displays and of its scrollback, and drops the rest.

A span set is emitted for a logical line when its marks differ from the last set emitted for the same
text in the session, including an empty set when a text's marks went away, and, while it has marks,
when the line appears on a row of the grid where it was not emitted, so the `LinkSpans` batch
beside it places its file marks on that row.

### Transport

_Serves: CLK-AREQ4, CLK-AREQ6, CLK-AREQ9._

Spans are ordinary **session events** (`SessionEvent::IdentifierSpans`, with the `LinkSpans`
batches of [Source-map format](#source-map-format)), persisted as AHR `RecAgentEvent`
records and delivered over the existing session-event stream (`GET /api/v1/sessions/{id}/events`,
paginated and live, with `reconstruct_session_events` read-back), and so are retractions. No new PTY
frame kind is added and no separate link file is written. Replaying a recording reproduces both the
native TUI and its marks. The Unix timestamp of either batch is a decimal JSON string (it can
carry nanoseconds beyond JavaScript's exact integer range); readers of `LinkSpans` also accept it
as a JSON number, so a recording that stores the number stays readable.

The registry's session source holds the sessions visible to the principal the session runs as, and
another viewer of the session may be allowed to see fewer. Before delivering a span set to a viewer,
the broker removes the session targets that viewer may not see, and the marks left with no target.
This is an access check on targets the stage already resolved, not recognition.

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
  zones in the `HitTestRegistry`, placed on the viewer's displayed logical lines by text as
  [Source-map format](#source-map-format) describes, with the viewer's current scroll offset.
- **TUI Agent Activity view**: an event-text batch applies to the event whose `timestamp` is its
  `event_timestamp`, whose text the view reads as the stage does
  (`ah_rest_api_contract::link_map::annotated_event_text`); a batch that names a timestamp two
  events with different texts share is not placed, because its offsets could count either text. The
  view keeps the marks of each line of that text keyed by the line's text, because a newline
  separates tokens, so no mark spans one, and a line's marks depend only on its text and the
  registry: two cards that show the same line carry the same marks. A card draws its event's text
  as lines (a thought's lines, a tool's output lines), each with its start possibly changed (a
  markdown bullet drawn as `•`, a heading's `#`s dropped, a code line indented, tabs expanded, a
  listing's line number set in a gutter); a thought's paragraph is one line made of the text lines
  it joins with a space, whose marks each keep their place in it. The card then wraps each line to
  its width: a message's first line starts in the header and continues in the body, a continued
  row is indented, and a row that still does not fit is cut off. A card at rest shows only the
  first rows of its body. A mark is placed on a line through the common suffix of the drawn text
  and the line's text, and is drawn on each row its characters fall on, with a click zone on each
  piece. It is drawn only when every one of its characters is drawn as it is: a mark that reaches
  into the changed start, a cut-off end, a row the card does not show at rest or a space the wrap
  dropped is not drawn, so a mark is never drawn on text it was not made for. A click names the
  line of event text and the mark, not the row, so it opens the same file at any width. A click on
  a file mark opens the file through the open routine a file mark of the native-TUI view uses
  ([Opening](#opening)).
  Spans reach the view on the session-event stream unconverted, beside the converted events the
  cards are built from, because that conversion has no form for a span batch.
- **WebUI xterm.js terminal**: a link provider offers the stage's spans as links, placed on the
  viewer's own grid by logical-line text; nothing is written into the byte stream. The panel reads
  the terminal `IdentifierSpans` batches of the session-event stream, finds the logical line of its
  buffer whose text equals the batch's `line_text` (rows joined across soft wraps, trailing blanks
  removed) and places each span's characters on that line's cells; it recognizes nothing. A
  `LinkSpans` batch whose `timestamp` an `IdentifierSpans` batch shares is dropped, so a line is
  never marked twice or on a row its anchor guessed wrong.

#### Identifiers a view leaves unmarked

_Serves: CLK-AREQ6._

Two cases leave a recognized identifier unmarked on purpose, because a mark there could sit on the
wrong text, and a wrong target is worse than none (CLK-AREQ6):

- **A batch naming a timestamp that two events with different texts share is not placed** by the
  TUI Agent Activity view. The batch counts characters of one text, and the view cannot tell which,
  unless the batch carries that text in `line_text` (the batches of relayed command output do); a
  batch naming a timestamp that the same text shares is placed. Test:
  `a_batch_naming_a_timestamp_two_texts_share_places_nothing`
  (`crates/ah-tui/src/view_model/event_text_marks.rs`).
- **A mark that reaches into a card line's changed start or its cut-off end is not drawn** by the
  Agent Activity view, nor one on a row the card does not show at rest or across a space its wrap
  dropped. A card may draw a line's start differently (a bullet, a dropped heading marker, an
  added indent or line-number gutter), may cut a row at the card's width and shows only the first
  rows of its body at rest; a mark is drawn only on characters the card draws unchanged. Opening
  the card draws a mark its rest state hid. Tests:
  `a_mark_reaching_into_a_changed_start_is_not_drawn` and
  `a_mark_reaching_past_the_cut_off_end_is_not_drawn`
  (`crates/ah-tui/src/view_model/event_text_marks.rs`), and in
  `crates/ah-tui/src/view/agent_session_view.rs`:
  `a_path_in_a_wrapped_paragraph_is_marked_where_it_is_drawn`,
  `a_path_in_the_header_summary_is_marked`,
  `a_path_longer_than_a_row_is_marked_on_both_rows_it_is_drawn_on`,
  `a_path_on_a_row_the_clamp_hides_is_not_marked_until_the_card_opens`,
  `a_mark_the_header_cuts_is_not_drawn` and
  `a_path_in_a_tool_cards_output_line_is_marked`.

#### The WebUI terminal panel

_Serves: CLK-AREQ4, CLK-AREQ6, CLK-AREQ9._

The terminal panel keeps every behavior of [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md)
TLINK-AREQ3 to TLINK-AREQ9 and takes the links from the stage's spans instead of its own matchers:

| Behavior kept                                                                                                                                                                                                                                                                                                                          | On the stage's spans                                                                                                                                                                                                                                                                                                          |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TLINK-AREQ3, click: a file opens in the files sidebar through `createFileLinkOpener` (diff when modified, read-only otherwise, at the line), several candidates open a menu; a session switches by client-side route change, and hovering it warms it through the warm-item cache; a URL opens in a new tab with `noopener noreferrer` | The action follows the span's kind; a file target carries `path`, `line` and `modified_in_session`, so the panel sends no `resolve-path` request; a session target carries the session id; a URL's target is its text                                                                                                         |
| TLINK-AREQ4, hover: underline, pointer cursor and a tooltip naming the action ("Open `src/lib.rs:12` in the sidebar", "Switch to session `<handle>` (`<short id>`)", "`2` files match `lib.rs`: click to choose")                                                                                                                      | The tooltip is built from the span's text, kind and targets (a session target carries its display handle and short id); the mark is visible before hover in the kind's style (CLK-AREQ3), and hover adds the emphasis                                                                                                         |
| TLINK-AREQ5, keyboard: Ctrl+Shift+L and the Links… control list the links of the visible screen, top to bottom                                                                                                                                                                                                                         | The list is the spans placed on the visible rows, in row order                                                                                                                                                                                                                                                                |
| TLINK-AREQ6, read-only viewers and ended sessions follow links the same way                                                                                                                                                                                                                                                            | Spans arrive on the session-event stream, which observers, watch-only viewers and recordings receive too                                                                                                                                                                                                                      |
| TLINK-AREQ7, a wrapped token is one link across its rows; columns are cells, so a wide character before a token does not shift it; links work on the alternate screen; nothing is cached by buffer line                                                                                                                                | Spans are placed by logical-line text through the panel's logical-line reader, which joins wrapped rows and maps offsets to cells; the active buffer is read when the provider is asked; span sets are keyed by line text, never by buffer line                                                                               |
| TLINK-AREQ8, the bytes written to xterm.js are the session's bytes                                                                                                                                                                                                                                                                     | Spans travel as session events, never in the PTY stream                                                                                                                                                                                                                                                                       |
| TLINK-AREQ9, handles: shape, resolution rules 1–4, precedence, superseded handles, the viewed session not linked to itself                                                                                                                                                                                                             | Shape and precedence are the stage's session kind ([Kind precedence](#kind-precedence)); which spellings link and the superseded and ambiguous answers are the session source's; the panel drops only a session target that is the page's own session, and the mark's extent stays claimed so nothing inside it links instead |

The inputs and expected results of the panel's matcher tests (`terminal-link-tokens`, the
recognition of `terminal-buffer-text`, `session-link-directory`) are cases of the registry's and the
stage's tests, so the links the panel takes from the stage's spans are the ones its matchers made.

### Glossary terms and tooltips

_Serves: CLK-AREQ2, CLK-AREQ10._

**The glossary is an org document.** `specs/Glossary.org` is the glossary, in the same family as the
issue and milestone files: an org document whose structure is fixed by a schema
(`ah-lib/specs/Glossary-Files.md`) and checked by `ah lint`, so the registry can load it without
guessing and a malformed entry is a lint failure. One heading per term; a property drawer on it
carries the optional `:aliases:` (other spellings that mark the same entry) and the section it
belongs to; the first paragraph of the entry is its **definition**, the text a tooltip shows. The
registry's glossary source reads only this file.

**Marking.** A term is matched on whole-word boundaries, case-insensitively for the spelling the
glossary gives (a term and its listed aliases only, with no stemming), and a glossary term is
offered a token last in [kind precedence](#kind-precedence), so a word inside a file path, URL,
commit or any other identifier is never marked as a term. The longest term wins when terms
overlap. The kind has its own entry in the style table, subdued next to the identifier kinds (a
dotted underline in the terminal where it can draw one), because terms are common words and a
page of loud marks would hide the identifiers.

**The tooltip.** A mark carries its glossary target `{ term, definition, anchor }` in the source
map, `definition` being the entry's first paragraph cut at a sentence boundary to at most 400
characters, so a client shows the tooltip without a request. A pointer resting on a term mark for
the **tooltip delay** (500 ms by default, [Configuration](#configuration)) shows the tooltip next
to the term; moving off the mark dismisses it; and a **click shows the tooltip at once**, without waiting for the
delay, and keeps it until the pointer moves off the mark or the next click elsewhere. A click does
not open another file: the tooltip carries an "open in glossary" action that follows the kind's open
command (default: the glossary file at the term's entry, in the default placement). The WebUI shows it as a
tooltip element; the terminal viewer draws it as a small box over the screen, on the next frame
after the delay elapses, and removes it on the next pointer movement off the mark. Like every
mark, a tooltip's term is placed by the displayed text (CLK-AREQ6), so a scroll or redraw that
moves the term moves or dismisses the tooltip.

### Marking style

_Serves: CLK-AREQ3._

One **style table** with an entry per kind (color and decoration, plus hover and focus emphasis) is
the only source of marking style. It is one data file, `crates/ah-identifiers/marking-styles.json`,
read by both viewers: the Rust viewers embed it at compile time (`include_str!`) and a unit test
requires an entry for every kind; the WebUI imports the same file as a JSON module at build time.
JSON because both languages parse it without a code generator, so neither can drift from a
generated copy. Each viewer adapts only what its medium cannot render (a terminal maps a color to
the nearest one it supports and a decoration it lacks to underline).

## Measurements

_Serves: CLK-AREQ5._

Measured on 2026-11-16 on an Intel Core i9-13900K (8 performance and 16 efficiency cores, NixOS,
Linux 6.18), a shared host whose load average was 12–20 during the runs. Workloads are deterministic
fixtures of realistic agent output (`ah_identifiers::fixtures`: tool-call rows under agent glyphs,
prose citing every kind, `cargo` diagnostics, a diff, URLs, code fragments and near-misses); the full
registry is 100 000 paths, 10 000 milestone, issue and requirement ids, 1 000 000 commits and 10 000
sessions. Times are the best of repeated runs on an optimized build unless noted. The test build
(`just test-rust-package ah-identifiers`, which runs the benchmarks as tests) compiles
`ah-identifiers` at `opt-level = 3` (the workspace `Cargo.toml` sets it for this crate in the dev
profile), so its assertions hold the code as it ships; at `opt-level = 0` a full screen took
1.6–1.7 ms.

**Lookup against registry size** (`registry_lookup.rs`: the 1 058 candidate tokens of one 200x60
screen, registry sizes measured in interleaved rounds so host load affects every size alike):

| Registry entries    | 10³     | 10⁴     | 10⁵     | 10⁶     | 10⁷     |
| ------------------- | ------- | ------- | ------- | ------- | ------- |
| registry, per token | 87.0 ns | 87.2 ns | 87.6 ns | 88.2 ns | 87.0 ns |
| linear scan         | 290 ns  | 1.9 µs  | 17.0 µs |         |         |

Across three optimized runs the registry took 87–94 ns per token, and within each run the five
sizes differ by at most 1.4 %; in four runs of the test build, at most 4.9 %. The benchmark fails
above 1.25x. The linear scan of the same entries (the negative control, which marks exactly what the
registry marks) grows six- to ninefold per order of magnitude, and the benchmark's check rejects it
(5.9x to 6.5x from 10³ to 10⁴ entries in every run). Per abbreviated-commit token, the hashed prefix
takes 14–16 ns for the screen's own tokens at every size and 14–50 ns for random tokens that miss
the caches (10³ to 10⁷ commits); a sorted array takes 89–196 ns and 95–359 ns. A hash probe touches a fixed number of memory
locations, so its cold cost is bounded by the memory latency of those accesses, while a binary search
touches one per level.

**Full screen** (`annotate_screen.rs`, 200x60, 11 313 characters, 207 marks of all seven kinds against
the full registry): 157–158 µs optimized (three runs), 178–196 µs on the test build (four runs). The
soft budget of CLK-AREQ5 is set to 1 ms: 6 % of a 60 Hz frame (16.7 ms), so annotating every visible
line on every frame stays a small share of one core, with five times the headroom of the slowest
measured build for slower hosts.

**On the recorder** (`crates/ah-recorder/benches/annotation_cost.rs`, per PTY chunk, a 200x60
`TerminalState`):

| Workload                          | Bytes per chunk | vt100 `process_data` | Read and compare rows | Annotate, every changed line | Annotate, with line cache |
| --------------------------------- | --------------- | -------------------- | --------------------- | ---------------------------- | ------------------------- |
| scroll (line output, 4 KiB reads) | 4 071           | 46–52 µs             | 55–63 µs              | 152–153 µs (57 lines)        | 12.5–12.7 µs (3.5 lines)  |
| redraw (1–3 rows in place)        | 438             | 16–18 µs             | 55–63 µs              | 6.3–6.5 µs (2.1 lines)       | 0.7–0.8 µs (0.1 lines)    |
| repaint (clear and redraw all)    | 11 828          | 535–599 µs           | 58–68 µs              | 175–181 µs (60 lines)        | 13–15 µs (3 lines)        |

Event text: 26–28 µs for a 2.3 KiB thought (39 marks) and 118–121 µs for a 9.2 KiB tool result
(165 marks). Each figure is the best of 15 passes, and the ranges span the three runs least disturbed
by the host's load (a fourth run under heavier load measured up to 1.5x more).
Reading the rows costs the same per run whatever the chunk, which is why the stage coalesces runs to
one per frame interval; annotation with the line cache stays below the vt100 model's own cost on
every workload.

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
that multiplexer is used regardless of the key, so views land in the user's real session. The outer
multiplexer is detected from the viewer's environment (`$TMUX`/`$TMUX_PANE`, `$ZELLIJ`, and the
others `ah editor-mux` already detects), not from the configured backend.

## Split routine

_Serves: CLK-AREQ8._

One routine opens every view beside the session (CLK-AREQ8). It decides the backend: under an outer
multiplexer that can split it uses that multiplexer's `split_pane` through the `Multiplexer` trait;
otherwise it composes `ah-mux-ah`'s building blocks (its pane and terminal types, split tree and
render helpers) inside the viewer's own surface. A multiplexer that can split but cannot aim the
split at a chosen pane, or cannot list the pane it made, counts as one that cannot split, because the
layout below (the anchor never split twice) needs both: GNU screen, and zellij below 0.44, which has
no `list-panes`, take the built-in path. The `ah` backend of the `Multiplexer` trait does not
split (`split_pane` answers `NotAvailable`), so the built-in path works on `ah-mux-ah`'s layout tree
directly rather than through the trait.

The routine has three parts, so the layout is decided once for every backend:

- a **layout planner** in `ah-mux-ah` (pure arithmetic over the shares of the panes it opened): which
  pane the next view splits, in which direction and at which share;
- an applier for an **outer multiplexer** in `ah-tui-multiplexer`, over the `Multiplexer` trait, which
  `ah-tui` and `ah editor-mux` (`ah-cli`) both use;
- an applier for the **built-in multiplexer** in `ah-tui`'s view compositor.

**Layout.** The **anchor** is the pane of the viewer that makes the first request (`$TMUX_PANE` and
the equivalents for an outer multiplexer, the viewer's own surface for the built-in one). The anchor
keeps half of the window and is never split twice: the first view takes the other half as one side
split, and each later view splits the largest of the routine's panes in the side split (the most
recently opened among equals) in half, vertically or horizontally per
`session-viewer.side-split-direction` (`auto` by default, which follows the pane's shape). The
largest-first rule keeps every view at least half the size of any other without resizing panes,
which the `Multiplexer` trait cannot do (it has no geometry or resize operation); the routine knows
each pane's share because it made every split itself. Closing the last view gives the anchor the
whole window again.

**Marking.** Panes the routine opens carry a marker so the next request and closing find them: under
an outer multiplexer the pane marker `ah_side_split=<anchor pane id>` (`tag_pane` and
`find_tagged_panes`, which tmux stores as a pane user option and zellij in the pane name), in the
built-in multiplexer the view's id in the compositor. The marker is separate from the identity stamps
`@ah_session_id`, `@ah_session_pid` and `@ah_attach_session` of
[tmux.md](Terminal-Multiplexers/tmux.md), which say which session runs in a pane: a view the routine
opens runs no session, and the stamps' rules are unchanged.

**tmux.** The routine splits with `split-window` targeted at the planned pane (`-t`) at the planned
share, and reads panes back with `list-panes`. The AH view button of
[tmux.md](Terminal-Multiplexers/tmux.md) is fleet tooling outside this repository that opens a
session viewer beside an agent's pane; that split is not one the viewer opens. The task-window
layout of tmux.md (editor, follower and logs panes of a task launch) is the dashboard's launch
layout, not a view opened beside a session, and is outside the routine.

**zellij.** The zellij backend's `split_pane` ignores the target pane and the share (it splits the
focused pane in half), so the zellij applier focuses the planned pane before splitting it; halving is
what the planner asks for. zellij 0.44.1 ignores that focus for a pane made from the command line and
always splits the newest pane, so from the fourth view on it halves the newest side pane rather than
the largest; the anchor is still split once, and the first three views follow the planner (operator,
2026-12-03: keep real zellij panes; a known limit until zellij honours the focus).

**Consumers, in the order they move onto the routine** (each step leaves no consumer splitting a
multiplexer itself among those already moved; the later ones depend on the earlier):

1. the tool-execution follower pane (`show-sandbox-execution`, `switchable.rs`
   `toggle_follower_pane`): one call site, built-in only, with an existing toggle and tests, so it
   proves the planner and the built-in applier first;
2. the in-viewer file view (`open_in_viewer` → `host_view`): the same compositor path; moving it
   replaces the compositor's split chain, in which each view halves the previous one (1/2, 1/4, 1/8 of
   the window), with the planner's layout;
3. the status-bar view switcher's views: it splits nothing itself, but adding and closing views go
   through the routine's markers once the views it lists do;
4. the editor opened from a click under an outer multiplexer (`agent_session_loop.rs`
   `dispatch_external_editor_open`), which splits the active pane on every click, a second split of the anchor: the
   first consumer of the outer applier, together with outer-multiplexer detection;
5. `ah editor-mux open-new` (`editor_mux.rs` `open_split`, `open_zellij`): a separate process that
   finds the anchor's side split through the marker, since its own current pane is not the viewer's;
6. the diff viewer and terminal views, which do not exist yet and are built on the routine directly.

No consumer splits a multiplexer itself.

Besides splits, the same building blocks provide the **full-screen view** (an `ah-mux-ah` window with
the session continuing underneath) and the **popup / floating overlay** (disambiguation, the
status-bar sub-menu), drawn internally on top of the viewer's own surface, whether the viewer runs
directly in a terminal or as one pane of an outer multiplexer; it never composites over an outer
multiplexer ([ah-agent-record.md](ah-agent-record.md) §6.0.4).

### Status-bar view switcher

_Serves: CLK-AREQ8._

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

_Serves: CLK-AREQ3, CLK-AREQ7, CLK-AREQ8, CLK-AREQ10._

| Key                                   | Values                                    | Default              | Meaning                                                                                                            |
| ------------------------------------- | ----------------------------------------- | -------------------- | ------------------------------------------------------------------------------------------------------------------ |
| `editor`                              | program name/path                         | platform `$EDITOR`   | Editor program; the default file command derives from it                                                           |
| `open.<kind>.command`                 | command template                          | per-kind default     | What runs to open a `<kind>` (`file`, `commit`, `milestone`, `issue`, `requirement`, `session`, `url`, `glossary`) |
| `open.<kind>.placement`               | `side-split`, `new-window`, `full-screen` | `side-split`         | Where it opens                                                                                                     |
| `session-viewer.side-split-direction` | `horizontal`, `vertical`, `auto`          | `default-split-mode` | Direction of the side split's subdivisions (reuses the dashboard `SplitMode` values)                               |
| `session-viewer.view-switcher`        | `on`, `off`                               | `on`                 | Status-bar switcher between session views and opened views                                                         |
| `session-viewer.click-to-open`        | `on`, `off`                               | `on`                 | Master toggle for marks and clicks in the terminal viewer                                                          |
| `session-viewer.tooltip-delay-ms`     | integer, 0 to 5000                        | `500`                | How long the pointer rests on a glossary term before its tooltip shows (the WebUI uses the same value)             |

All keys follow the standard configuration precedence and origin tracking in
[Configuration.md](Configuration.md).

## Testing

Follow [Designing-Automated-Tests.md](../docs/contributors/Designing-Automated-Tests.md) (lowest layer
first, plus a higher-layer test at the user boundary):

- **Registry**: zero/one/many lookups per kind, source additions and removals visible to the next
  lookup, a benchmark showing lookup time independent of registry size with a linear scan as its
  negative control, and the full-screen budget of CLK-AREQ5 (`crates/ah-identifiers/benches/`, run as
  tests by `just test-rust-package ah-identifiers`).
- **Resolver and annotation unit tests**: absolute, cwd-relative, partial relative with prefix filter,
  bare filename with several candidates, `:line:col` suffixes, `..`/`.` normalization, snapshot-scoped
  results, ranking, non-identifier rejection (URLs in path position, flags, hex words that are no
  commit), long and short commits, ambiguous short hashes, ids/names/handles, URL boundaries; the same
  text as PTY output and as an event yields the same marks; a file registered after an event (or a
  line that left the screen) cited it marks that event (or line text) through the miss table, and an
  entry dropped from the full miss table does not.
- **Wire tests**: the SSZ golden of `SessionEvent` still decodes and writes `LinkSpans` unchanged;
  a batch with file marks is written as `LinkSpans` then `IdentifierSpans` with one timestamp, and a
  reader that knows both shows each mark once.
- **Live-screen tests** (CLK-AREQ6): a scripted agent that scrolls, redraws in place, clears, resizes and
  switches screens, with marks and a click asserted against the screen after every step, through a real
  PTY; a WebUI terminal narrower than the recorder's grid places marks by line text.
- **Hit-test unit tests** in both implementations plus the cross-language conformance suite.
- **Split routine tests**: layout arithmetic; the same open sequence under real tmux, real zellij and
  the built-in multiplexer leaves the anchor's size unchanged; no consumer splits directly.
- **Style test**: both viewers read the same style table.
- **Glossary tests** (CLK-AREQ10): the schema accepts a conforming `Glossary.org` and rejects each
  malformed entry (no definition, duplicate term, alias that is another entry's term); a term inside
  a path or URL is not marked; a hover shorter than the delay shows no tooltip one that rests for
  it shows the definition, a click shows it at once, on every surface that has a pointer, with the tooltip dismissed by moving
  off or by the term leaving the screen.
- **Spec lint**: every design section names the requirements it serves, and every requirement is
  served (`crates/ah-cli/tests/spec_areq_coverage.rs`).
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
- [Terminal-Multiplexers/tmux.md](Terminal-Multiplexers/tmux.md) — the tmux backend, its pane stamps
  and the AH view button
- [Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md) — the status bar the view switcher sits in
- `crates/ah-recorder/` — passthrough recorder and vt100 `TerminalState`
- `crates/ah-tui/src/viewer.rs` — `HitTestRegistry` mouse-click seam
- `crates/ah-mux-ah/src/lib.rs` — the built-in multiplexer
- `crates/ah-mux-core/src/lib.rs` — the `Multiplexer` trait (`split_pane`, `tag_pane`, `find_tagged_panes`)
- `crates/ah-cli/src/editor_mux.rs` — external multiplexer dispatch
- `crates/ah-rest-server/src/handlers/sessions.rs` — broker endpoints
- `crates/ah-agents/src/output_matchers/text_utils.rs` — ANSI/OSC-8 stripping utilities the stage reuses
- [aHash](https://github.com/tkaitchuck/aHash) — the keyed hash of the registry's tables
- [git `core.abbrev`](https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreabbrev) — the
  default abbreviation length of commit names
