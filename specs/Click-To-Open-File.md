# Click-to-Open-File — Opening Files from the Session Viewer and WebUI

**Status:** Draft (approved design direction)
**Audience:** TUI/CLI developers, WebUI developers, REST/daemon owners
**Related:** [ah-agent-record.md](ah-agent-record.md) (SessionViewer UI),
[Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md),
[WebUI-PRD.md](WebUI-PRD.md) (Task Details diff sidebar),
[Terminal-Multiplexers/TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md),
[Configuration.md](Configuration.md), [Auto-Daemonization.md](Auto-Daemonization.md)

## Summary

Agents constantly print file paths — in their native TUI output, in tool
results, in thoughts, and in diffs. This spec defines a single behavior, shared
by the terminal SessionViewer and the WebUI Task Details page: **clicking a file
path opens that file**. In the terminal it opens in the user's configured
`$EDITOR` through the active terminal multiplexer (or, with no multiplexer, in a
split view inside the session viewer). In the WebUI it opens in the files/diff
sidebar.

The hard part is that agents cite paths **inconsistently** — absolute,
workspace-relative, cwd-relative, bare filenames, and paths with trailing
`:line:col` locations. Detection must be robust against all of these, and the
authoritative workspace file list is **not available on the client** (the WebUI
is remote; the TUI may be a thin client of a broker). The design therefore does
the resolution **on the executor** — the process that drives the session and owns
the workspace — which **eagerly** matches path tokens against its workspace file
index as content is produced and ships the results as a **sidecar source map**
alongside the content. The client only consumes that map to render links and
hit-test the mouse; it never scans for paths or resolves them, except the
WebUI terminal panel (see the amendment under
[WebUI (Task Details page)](#webui-task-details-page)).

## User-facing behavior

### Terminal (SessionViewer)

- Hovering a detected path in the terminal grid underlines it; the cursor
  becomes a pointer affordance and a footer hint shows the open action.
- Clicking it opens the file per the configured editor placement (see
  [Editor launching and placement](#editor-launching-and-placement)):
  - **Under an external multiplexer** (tmux, zellij, wezterm, …): open the
    editor command in a new pane / new window / existing editor per config.
  - **Under Agent Harbor's own multiplexer, or not under any multiplexer**:
    open the file as a **third view** inside the session viewer — a split pane
    (horizontal or vertical per config) hosting the editor, rendered by
    Agent Harbor's own multiplexer (`ah-mux-ah`). This is available in both the
    native-TUI view and the Agent Activity view.
- If the link carries **more than one** candidate target, a disambiguation popup
  lists them; selecting one opens it. Paths that resolved to **zero** targets are
  never marked as links (the text stays inert).
- A `:line[:col]` suffix on the path opens the editor at that location.

Keyboard parity: a focused path token can be opened with
`keys:activate-current-item`; the whole feature is reachable without a mouse.

### WebUI (Task Details page)

- File paths in the activity timeline (thought text, tool output,
  `EDITED`/`READ`/`DELETED` cards, native-output blocks) arrive **already marked as
  links** by the executor's source map (relayed by the broker) and render as links.
- Clicking a link opens the file in the right **files/diff sidebar**: if the file
  is part of the session's changes, its diff is shown (the existing
  `handleFileClick` → `requestSessionFileDiff` path); if it is an unmodified file,
  its content is fetched and shown read-only.
- Links with multiple candidate targets render a small popover menu; text with no
  target is not a link.

> The linkification sources in the WebUI are activity-stream text and the live
> **Terminal panel** (xterm.js) added to Task Details (see
> [WebUI-PRD.md](WebUI-PRD.md)); the open target is the diff sidebar, not a new
> terminal pane. The xterm.js buffer is linkified from the same server source map,
> using the same map-driven hit-testing as the terminal SessionViewer.
>
> **Amendment (2026-11-05, operator request R24):** the WebUI terminal panel
> also recognizes path-shaped tokens in its own buffer, and resolves each one
> before it shows a link: an executor span covering the token first, then
> `POST /sessions/{id}/resolve-path` (on hover, cached per token), then a
> file-metadata check of a workspace-relative token where the server cannot
> run `resolve-path` for the session. A token that resolves to nothing is
> still never a link. This is the one client that scans text for paths; the
> activity timeline and the TUI keep the rule below. Requirements:
> [WebUI-Terminal-Links.md](WebUI-Terminal-Links.md) TLINK-AREQ2.

## Architecture: executor-side eager resolution + sidecar source map

The authoritative decision "this span of text is a link to file X" is made
**eagerly on the executor** — the process that drives the actual session and is
**co-located with the workspace filesystem** — as content is produced, before it
is sent to any client. Only the executor has the workspace file list, so only it
can reliably resolve the inconsistent path citations agents emit. Alongside the
textual content the executor emits a **sidecar source map**: a list of spans, each
tagging a range of the content with one or more resolved workspace file targets
(and any `:line:col`).

**Roles (do not conflate them):**

- **Executor** — the process running the agent and owning the workspace and the
  session's PTY/vt100 model. In local mode this is the recorder
  (`ah agent record` / the passthrough recorder). In remote mode it is an enrolled
  executor on another host (see [Executor-Enrollment.md](Executor-Enrollment.md)).
  The executor builds the workspace file index, resolves paths, and produces the
  source map. It is the **only** component that touches the workspace.
- **Agent Harbor server (`ah serve`) — a broker.** It relays the content and its
  source map from the executor to clients (and may persist them to AHR), but it
  does **not** own the workspace and does **not** resolve paths itself. In remote
  mode the workspace lives on the executor host, not on `ah serve`.
- **Local daemon** — in local mode the per-user daemon
  (see [Auto-Daemonization.md](Auto-Daemonization.md)) plays the broker/aggregator
  role and happens to be on the same host as the executor, but the workspace-owning
  work is still the recorder/executor's, not the daemon's as a broker.
- **Client** — the TUI viewer or the WebUI. Consumes the map; never scans for paths
  and never does a per-click resolution round-trip.

Clients consume the map to render links (WebUI), draw the clickable overlay and
hit-test the mouse (TUI), or register clickable ranges (xterm.js) — and on click
they look up the target(s) already present in the map and open the file. This keeps
the robust, file-list-dependent logic on the executor (where the files are) while
the client does only the cheap, local "is there a link under the cursor?" and
"open it" work, and the broker only forwards.

### What runs where

| Concern                                                                                                       | Runs on                                       | Notes                                                              |
| ------------------------------------------------------------------------------------------------------------- | --------------------------------------------- | ------------------------------------------------------------------ |
| Scan produced content for path tokens; resolve each to workspace target(s) at the viewed snapshot; emit spans | **Executor** (recorder / enrolled executor)   | Eager, streaming; uses the workspace filename index it alone holds |
| Relay the content + source map to clients (and persist to AHR)                                                | **Broker** (`ah serve` / local daemon)        | Same relay path as `SessionEvent`s / `PtyData`; no resolution here |
| "Is there a link under the mouse?" + render link/overlay                                                      | **Client** (WebUI DOM, TUI overlay, xterm.js) | Local lookup against the current map                               |
| On click, pick target(s) from the map and open (editor / sidebar)                                             | **Client**                                    | No round-trip; disambiguation comes from the map's candidate list  |

### Resolution (the executor's eager filter)

For each path-shaped token the executor finds in outgoing content it resolves
against a **workspace filename index** at the viewed point `P` — a multimap
`basename → [workspace-relative paths]` built by walking the workspace tree
(respecting VCS and Agent Harbor ignore rules) at the selected snapshot/branch,
cached per `(session, snapshot)` and invalidated when the viewed snapshot changes:

1. **Normalize** the token: strip surrounding punctuation/quotes and OSC-8
   wrappers, expand `~`, collapse `.`/`..`, and split off a trailing location
   suffix (`:line`, `:line:col`, `(line)`, `(line-range)`, `#Lline`). Obvious
   non-paths (URL schemes, flags like `--foo`) are skipped.
2. **Absolute path** inside the workspace root → the target is that path; verify
   it exists at `P`.
3. **Relative or bare** — the robust path:
   a. `base = basename(token)`; look up `candidates = index[base]`.
   b. If the token has directory components `D`, **filter** `candidates` to those
   whose path ends with the suffix `…/D/base` (drops candidates whose remaining
   path doesn't match the cited prefix). This makes cwd-relative and partial
   citations (`src/foo.rs`, `../foo.rs`, `pkg/mod/foo.rs`) resolve correctly.
   c. Bare filename → keep all `candidates`.
4. **Rank**: files under the agent's cwd at `P` first, then session-modified, then
   shortest path, then most-recently-modified.
5. Emit `0`, `1`, or `many` targets. **Zero** → no span (the text stays inert).
   **One** → a direct link. **Many** → a link whose map entry lists all candidates
   (the client disambiguates on click).

Determinism: given the same workspace snapshot and token, resolution is
deterministic and independent of index build order.

### Source-map format

A map entry is a `(span, targets)` pair:

- **span** locates the link in the content's own coordinate system:
  - **Activity text** (thoughts, tool output, cards): a character range
    `[start, end)` within the event's text field.
  - **Terminal / PTY grid** (native TUI, xterm.js): anchored both by **PTY byte
    offset** (`anchor_byte`, the coordinate snapshots already use) and by
    **(line index, column start/end)** in the vt100 grid, so a client that
    reconstructs the grid places the overlay at the right cells. When a line is
    overwritten (`\r`), the executor re-emits that line's spans against the new
    content — link spans track the live line the way snapshot associations track
    the active line (see [ah-agent-record.md](ah-agent-record.md) §7).
- **targets**: one or more `{ path, exists, is_dir, modified_in_session, line?, col? }`.

### Transport of the source map

**Reuse existing mechanisms — do not invent parallel ones.** The native TUI is
already **precisely recreated from the AHR file** (the `RecData`/`RecResize`
records replayed through the vt100 model — see
[ah-agent-record.md](ah-agent-record.md) §7 and `ah agent replay`), and the
session already streams over established channels. The source map is delivered as
**ordinary session events**, not a new frame protocol or sidecar file:

- **Both activity-text and terminal link spans are carried as `SessionEvent`s**,
  persisted as the existing AHR **`RecAgentEvent`** records (a new event-kind tag
  for link spans) and delivered over the existing **session-event stream** (the
  paginated + live `GET /api/v1/sessions/{id}/events` API and its
  `reconstruct_session_events` read-back). For **activity text** the span is a
  character range on the event's text. For **terminal** content the event carries
  the `anchor_byte` + (line index, col range), and the client overlays it on the
  vt100 grid **by `anchor_byte`** — exactly the correlation `RecSnapshot` already
  uses to place snapshot indicators against PTY bytes (see
  [AHR-Event-Fusion.md](AHR-Event-Fusion.md)). No new PTY frame kind is added to
  the `/pty` SSE, and no separate link file is written.
- A `link_spans` event's Unix timestamp is a **decimal JSON string**. The value
  can carry nanoseconds and therefore exceeds JavaScript's exact integer range;
  clients must retain the string until they normalize or compare it. Readers
  accept the historical JSON-number representation for recorded-event
  compatibility, but producers emit decimal text.
- **Replay linkifies for free.** Because the link spans live in the AHR as
  `RecAgentEvent`s alongside the `RecData`, replaying a recording reproduces both
  the native TUI _and_ its links with no extra machinery.
- **On-demand fallback**: `POST /api/v1/sessions/{id}/resolve-path`
  (`{ token, line?, col?, at_snapshot?, cwd? }` → `{ candidates, resolution }`,
  contract in [REST-Service/API.md](REST-Service/API.md)) is the **one genuinely new
  endpoint**, for ad-hoc cases (a user manually selects arbitrary text). It reuses
  the executor's index (the same machinery behind `GET /sessions/{id}/files` /
  `list_session_files`); the broker **forwards it to the executor** that owns the
  workspace. Off the hot path.
- File bodies/diffs for the sidebar likewise resolve against the executor's
  workspace: `GET /api/v1/sessions/{id}/files/content/*path` (content) and
  `GET /api/v1/sessions/{id}/diff/*path` (per-file diff). The file index reuses the
  machinery behind `GET /sessions/{id}/files` (`list_session_files`) — which reads
  the executor's workspace at `P` — but covers the **whole workspace**, not just
  modified files.

### Client rendering and hit-testing (two implementations, one contract)

The "given the map and a cursor position, is there a link here and what are its
targets?" logic is small and self-contained. It is implemented **twice** — once in
**Rust** (the TUI SessionViewer / Agent Activity view) and once in **TypeScript**
(the WebUI DOM and the xterm.js terminal) — because the two run in different
runtimes. That duplication is acceptable and deliberate; the source-map format is
the shared contract, and a **cross-language conformance test suite** runs the same
fixture maps + cursor positions through both implementations and asserts identical
results, so they cannot drift. Compiling the Rust implementation to WebAssembly for
the browser is a documented alternative; it is gated on **measuring** the WASM
bundle-size and integration cost against the maintenance cost of the conformance
suite, and the two-implementation path is the default until that measurement says
otherwise.

Each surface then renders from the shared result:

- **WebUI activity text**: map spans become link nodes before the content is
  displayed; clicking opens the file in the files/diff sidebar.
- **TUI SessionViewer / Agent Activity view**: map spans drive an **overlay** —
  underlined on hover with a footer hint; mouse clicks are hit-tested against the
  map (via the existing `HitTestRegistry`) using the current scroll offset, and
  open per the editor placement below.
- **WebUI xterm.js terminal**: the same result feeds xterm.js's link API; map spans
  become clickable ranges whose handler emits an open-in-sidebar event, matching the
  TUI behavior.

## Editor launching and placement

Resolution yields a workspace-relative path (+ optional `line`/`col`). The client
opens it according to configuration.

### Command template

- `editor` (existing key) — the editor program (e.g. `nvim`, `hx`, `emacs`).
- `editor.open-command` (new) — a command template with `{file}`, `{line}`,
  `{col}` placeholders. Default derived from `editor` (e.g.
  `nvim +{line} {file}`, `emacsclient +{line}:{col} {file}`). This is the single
  hook a user overrides to change _what_ runs — e.g. point it at an editor server
  (`nvim --server … --remote`, `emacsclient`, `code -g {file}:{line}:{col}`) to
  reuse an **existing** editor instance.

### Placement

- `editor.placement` (new) — where the editor opens:
  `existing` | `new-pane` | `new-window` | `split-horizontal` | `split-vertical`.
  Default: `new-pane` under a multiplexer; `split-vertical` for the in-viewer
  view.
- **Under an external multiplexer**: dispatch through the multiplexer backend
  (extends `crates/ah-cli/src/editor_mux.rs`, which already opens editors in
  tmux/zellij) — `new-window` → `open_window`, `new-pane`/`split-*` →
  `split_pane` with the requested `SplitDirection`.
- **Under Agent Harbor's own multiplexer, or no multiplexer**: Agent Harbor hosts
  the editor itself using `ah-mux-ah`, running the editor command in a new pane's
  PTY. How that pane is presented **reuses the existing `SplitMode` algorithm** that
  already governs how new session windows open from the TUI dashboard
  (`ah_domain_types::SplitMode` = `none` | `horizontal` | `vertical` | `auto`,
  applied by `crates/ah-tui-multiplexer/src/session_launcher.rs`), selected by
  `session-viewer.file-open-split-mode`, which **when unset inherits the dashboard
  `default-split-mode`** (set it only to override file-opens specifically):
  - `horizontal` / `vertical` / `auto` — the editor opens **beside** the session as
    a split pane (`auto` lets the multiplexer choose the direction). The opened file
    is an additional view alongside the native TUI and the Agent Activity UI,
    navigable with the `ah-mux-ah` focus controls.
  - `none` — the editor opens as a **full-screen view** (an `ah-mux-ah` window/tab,
    exactly as `SplitMode::None` opens a new dashboard window) that replaces the
    session on screen rather than sharing it. The session keeps running underneath;
    the user moves between the session views and the opened file(s) through the
    **status-bar view switcher** (below). This suits small terminals or users who
    prefer one thing at a time.
- `existing` placement uses `editor.open-command`'s remote form to hand the file
  to a running editor; if no editor server is reachable it falls back to
  `editor.placement`'s non-`existing` default.

Backend selection honors the existing `terminal-multiplexer` key
(`tmux` | `zellij` | `ah` | … ; see [Configuration.md](Configuration.md)). When
Agent Harbor was launched under an external multiplexer, that multiplexer is used
regardless of the key, so opened files land in the user's real session.

## Multiplexer view substrate (splits, full-screen, popups)

The in-viewer file view, the disambiguation popup, and the view switcher are all
composed from **`ah-mux-ah`'s building blocks** — its state-carrying pane/terminal
types (`AhPane`, `TerminalState`), its split/layout tree, and its render helpers,
which already back tabs, horizontal/vertical split panes, pane zoom, and vt100→ratatui
rendering. The viewer composes these blocks directly (it does not drive the
AH-agnostic `Multiplexer` trait). Capabilities this feature adds to the building-block
set (see
[TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md)):

- **In-viewer split pane** hosting an editor PTY beside the session
  (`SplitMode` `horizontal`/`vertical`/`auto`, reusing the dashboard split layout).
- **Full-screen view** — the opened file occupies the whole viewer as an
  `ah-mux-ah` window/tab (`SplitMode::None`), the session continuing underneath.
- **Popup / floating overlay** — a new `ah-mux-ah` building block (a floating-overlay
  pane type + render helper) for disambiguation and quick file preview, closable with
  `keys:dismiss-overlay`, drawn **internally** on top of the viewer's own surface.
- **Layered rendering (internal)** — composing those blocks, the viewer draws popups
  and the status-bar sub-menu in a later overlay pass **on top of** the pane content
  (correct z-order/clipping). This works the same whether the viewer runs directly in
  a terminal or as one sub-window (pane) of an **outer** multiplexer — the viewer
  splits and overlays _inside_ its own pane either way. It never composites over an
  outer multiplexer, and needs no fallback; the outer mux is only a destination for
  new top-level panes (`editor.placement` new-pane/new-window). See
  [ah-agent-record.md](ah-agent-record.md) §6.0.4.

### Status-bar view switcher

Because full-screen mode (and multiple open files) means more than one view exists
but only one is on screen, the session viewer's **status bar** carries a **view
switcher** (`session-viewer.view-switcher`). It:

- shows the **currently displayed view** — which session/primary view (native TUI
  or Agent Activity) or which opened file is in front;
- lets the user **move between views** — a keyboard shortcut cycles them, and
  clicking the switcher opens a **sub-menu** (an `ah-mux-ah` popup) listing the
  session's primary views and each opened file, with the active one marked; select
  to bring it forward, and close/`keys:dismiss-overlay` an opened file to drop it;
- **generalizes the runtime Native ⇄ Activity switch** (see
  [ah-agent-record.md](ah-agent-record.md) §6.0.2): with no files open the switcher
  is just that two-way toggle; as files are opened full-screen it grows into the
  full view list. In `split` mode the switcher is still available but the views are
  already co-visible, so it mainly moves focus.

The same switcher governs the tool-execution follower panes
(`show-sandbox-execution`), which are views on the same compositor.

## Disambiguation

When a clicked span's map entry carries **more than one** target (the candidates
were already delivered in the map — no round-trip):

- **TUI**: an internal `ah-mux-ah` overlay popup lists the candidates ranked as
  above; arrow keys + `keys:activate-current-item` select, `keys:dismiss-overlay`
  cancels. Selecting opens per placement.
- **WebUI**: a small popover menu anchored to the link lists the candidates; click
  or keyboard selects; Escape dismisses.

## Configuration

| Key                                   | Values                                                                 | Default                   | Meaning                                                                                 |
| ------------------------------------- | ---------------------------------------------------------------------- | ------------------------- | --------------------------------------------------------------------------------------- |
| `editor`                              | program name/path                                                      | platform `$EDITOR`        | Editor program (existing key)                                                           |
| `editor.open-command`                 | command template (`{file}`,`{line}`,`{col}`)                           | derived from `editor`     | What runs to open a file                                                                |
| `editor.placement`                    | `existing`,`new-pane`,`new-window`,`split-horizontal`,`split-vertical` | `new-pane` (external mux) | Where the file opens **under an external multiplexer**                                  |
| `session-viewer.file-open-split-mode` | `none`,`horizontal`,`vertical`,`auto` (`SplitMode`)                    | `default-split-mode`      | In the built-in viewer: `none` = full-screen, else split (reuses dashboard `SplitMode`) |
| `session-viewer.view-switcher`        | `on`,`off`                                                             | `on`                      | Status-bar switcher between session views and opened files                              |
| `session-viewer.click-to-open`        | `on`,`off`                                                             | `on`                      | Master toggle for click-to-open in the terminal viewer                                  |

All keys follow the standard configuration precedence and origin tracking in
[Configuration.md](Configuration.md).

## Testing

Follow [Designing-Automated-Tests.md](../docs/contributors/Designing-Automated-Tests.md)
(lowest layer first, plus a higher-layer test at the user boundary):

- **Resolver / eager-filter unit tests** (server): absolute-in-workspace,
  cwd-relative, partial relative with prefix filtering, bare filename with multiple
  candidates, `:line:col` suffix parsing, `..`/`.` normalization, snapshot-scoped
  results, ranking order, and non-path rejection (URLs, flags). Zero/one/many
  outcomes emit zero/one/multi-target spans.
- **Source-map emission tests**: spans attached to activity events; PTY `link`
  frames for terminal lines, including re-emission when a line is overwritten
  (`\r`) so the span tracks the live line/`anchor_byte`.
- **Hit-test unit tests** (both implementations): given a map and a cursor
  position, correct span-under-cursor detection across scroll offsets; multi-target
  spans report all candidates. A **cross-language conformance suite** feeds shared
  fixtures to the Rust and TypeScript implementations and asserts identical results.
- **Placement / view tests**: `split` opens beside the session in the configured
  direction; `full-screen` opens a full-screen tab and the status-bar view switcher
  cycles/selects among session views and opened files; closing an opened file drops
  its view.
- **On-demand fallback tests**: `POST /sessions/{id}/resolve-path` for each outcome
  and `at_snapshot` correctness.
- **TUI placement tests**: editor-launch command assembled correctly for each
  placement across mux backends (tmux/zellij/ah); in-viewer split fallback when no
  multiplexer; disambiguation popup selection; `:line` passthrough.
- **WebUI tests**: map-driven linkification of activity text and the xterm.js
  buffer; click → sidebar open (diff for modified, read-only content otherwise);
  ambiguous popover; unit + scenario + Playwright layers per WebUI testing
  architecture.
- **Real-agent E2E (highest layer)**: the ultimate coverage drives **real agents**
  (LLM mocked via the LLM API Proxy) through **scenario files** (`tests/scenarios/`)
  in the `tests/e2e-tests/acp-client-runs-scenario/` harness, and exercises the
  **real session-viewer TUI** with the `tui-testing` framework (`crates/tui-testing`,
  see [Testing-External-TUI-Programs.md](Testing-External-TUI-Programs.md)) —
  spawning the viewer in a real PTY so a scenario that prints a file path can be
  clicked, the editor opened (split and full-screen), and the status-bar view
  switcher driven — plus TestBackend golden snapshots
  ([TUI-Testing-Architecture.md](TUI-Testing-Architecture.md)) for deterministic
  rendering. Run as a matrix across the supported agents.
  - **New `tui-testing` primitives** are required and must be built first: today
    the framework has `send_mouse_click(col,row)` and scroll but **no mouse
    motion or content-addressed clicking**. Add: **mouse move / hover** (and
    button-held **drag**) so hover-underline and overlay affordances can be
    exercised; and **match-by-screen-content clicking** — `find_text(substr)` →
    cell coordinates and `click_text(substr[, occurrence])` — so a test clicks the
    rendered path/label without hard-coding coordinates that shift with layout.
    These build on the existing vt100 `screen()`/`screen_contents()` inspection.
- **Cross-surface parity under the same scenario files**: the **same scenario
  files** drive both the TUI E2E (above) and the **WebUI E2E** (Playwright, which
  has native mouse-move / coordinate / get-by-text clicking), so one scenario
  (e.g. "agent prints a file path, user clicks it") is asserted on **every
  surface** it can appear on: the native-TUI SessionViewer, the Agent Activity
  view, the WebUI activity timeline, the WebUI xterm.js terminal, and the resulting
  diff-sidebar / editor open. This mirrors the existing cross-network parity
  pattern and keeps the surfaces from drifting.

## References

- [Executor-Enrollment.md](Executor-Enrollment.md) — the executor role that owns the workspace and drives the session
- [Auto-Daemonization.md](Auto-Daemonization.md) — the local daemon / broker role
- `crates/ah-recorder/` (passthrough recorder + vt100 `TerminalState`) — the executor-side producer of the eager resolution + source map
- `crates/ah-tui/src/viewer.rs` — `HitTestRegistry` mouse-click seam for path hit zones
- `crates/ah-mux-ah/src/lib.rs` — AH native multiplexer (tabs/splits/zoom; popup + editor-pane host to be added)
- `crates/ah-cli/src/editor_mux.rs` — editor-in-multiplexer dispatch to extend (add `ah` + split placement)
- `crates/ah-rest-server/src/handlers/sessions.rs` — broker endpoints (`list_session_files`, `read_session_file_content`, `get_session_file_diff`; `resolve-path` forwarding)
- `webui/shared/src/components/task-details/ModifiedFiles.tsx` + `webui/app/src/routes/(app)/tasks/[id].tsx` `handleFileClick` — WebUI sidebar open path
- `crates/ah-agents/src/output_matchers/text_utils.rs` — ANSI/OSC-8 stripping utilities to reuse in the eager scanner
