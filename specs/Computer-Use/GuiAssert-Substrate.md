<!-- cspell:words guiassert GUIASSERT NDJSON AXDocument wlrctl wtype SSIM xtest unprobed -->

# Computer Use — the GuiAssert Desktop Substrate

> **Status:** 🚧 In Progress — this consumer specification matches the frozen
> contract `guiassert-desktop/1.0`; the Nix packaging (GA2) and the binding
> crate with its contract tests and the opt-in `--substrate guiassert` routing
> (GA3) are implemented and await independent verification; the vision verbs and
> the X11 scroll unit (GA4) are implemented and await verification. GA5a steps
> 1–3 route the session lifecycle, recording start/stop by id, capture passes,
> scripts and human cadence (reviewed); its remaining steps route agent-owned
> sessions (`ah agent start --with-desktop`), restate the Linux computer-use
> suite for the selected substrate, and make GuiAssert the **Linux default**
> (implemented, awaiting review). The native desktop backends remain the
> default on macOS and Windows, and selectable everywhere.
> Execution: [2026-10-20-GuiAssert-Desktop-Substrate.milestones.org](../../milestones/2026-10-20-GuiAssert-Desktop-Substrate.milestones.org).

This is a companion to [Computer-Use.md](Computer-Use.md). It specifies how
`ah desktop` (and the desktop MCP server built on it) drives **GuiAssert** as
its desktop substrate, in the same way
[VM-Orchestration-Overview.md § The gosti substrate](../VM-Orchestration/VM-Orchestration-Overview.md#the-gosti-substrate-gostiorchestrator)
drives gosti for virtual machines.

## Overview

Agent Harbor's desktop automation converges on **GuiAssert** (Nim, MIT,
`metacraft-labs/GuiAssert`) as the _single_ implementation of the desktop
mechanisms: screen and window capture, recordings, OCR, accessibility-tree
reads and element actions, synthetic pointer and keyboard input, window
placement, application launch, and off-screen desktop sessions, on macOS, Linux
and Windows.

Agent Harbor does not link GuiAssert's code and does not copy any of it.
GuiAssert is a separate program with a fixed JSON contract, and Agent Harbor
runs it:

- `guiassert <verb> …`: one child process per verb, one JSON envelope on
  stdout, a frozen exit code;
- `guiassert serve`: a long-lived daemon that speaks the same verbs as NDJSON
  over its stdin/stdout or a Unix domain socket.

A thin Rust binding crate, `crates/ah-desktop-guiassert` (☐), runs those
programs and parses the contract. It contains no capture, OCR, tree, input or
session logic of its own. GuiAssert knows nothing of Agent Harbor.

The authoritative wire contract is GuiAssert's
[`Planned-Work/Desktop-Substrate.md`](https://github.com/metacraft-labs/GuiAssert/blob/agents/Planned-Work/Desktop-Substrate.md)
(repository `metacraft-labs/GuiAssert`, branch `agents`): §5 (coordinates), §6
(sessions), §7 (the CLI contract `guiassert-desktop/1`: invocation, envelope,
exit codes, serialization, verbs, state directory, versioning) and §8
(`guiassert serve`). The shared execution ledger, including the contract
changes Agent Harbor asked for before GuiAssert freezes contract 1.0, is
[`Planned-Work/Desktop-Substrate.milestones.org`](https://github.com/metacraft-labs/GuiAssert/blob/agents/Planned-Work/Desktop-Substrate.milestones.org).
Where this document and that contract disagree, the contract wins and this
document is corrected.

## Implementation Status

| Component                                                                  | Status | Notes                                                                                                                                                                                                                                                |
| -------------------------------------------------------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| This consumer specification                                                | 🚧     | Reconciled with the frozen contract 1.0 (C1–C17 all accepted, GS2.1)                                                                                                                                                                                 |
| Nix flake input and dev-shell `PATH`                                       | 🚧     | GA2: `guiassert` input, both binaries on the dev-shell `PATH`, `guiassert` on the `ah` runtime `PATH`; awaits verification                                                                                                                           |
| `ah-desktop-guiassert` binding crate (CLI and serve transports)            | 🚧     | GA3: implemented; awaits verification                                                                                                                                                                                                                |
| Contract tests against `guiassert-fixture` (`just test-guiassert-binding`) | 🚧     | GA3: implemented; awaits verification                                                                                                                                                                                                                |
| Routing of the `ah desktop` verbs and the MCP tools                        | 🚧     | GA3: the verbs listed under [Routed in GA3](#routed-in-ga3); GA5a: session lifecycle, `record-start`/`record-stop`, `capture-pass`, `run-script`, human cadence (reviewed), agent-owned sessions (awaits review) ([Routed in GA5a](#routed-in-ga5a)) |
| Vision verbs (`vision-compare`, `vision-segment`, `vision-windows`)        | 🚧     | GA4: typed on both transports, consumed by `crates/ah-screen-activity`; awaits verification                                                                                                                                                          |
| Default flip, per platform                                                 | 🚧     | Linux (GA5a): **flipped** (awaiting review): every routed verb and agent-owned sessions, the Linux suite green on the default substrate (`just computer-use-guiassert-linux`). macOS after GS12, Windows after GS14 (GS15)                           |
| Removal of the duplicated native Rust backends                             | ☐      | Only after parity on every platform (GS16)                                                                                                                                                                                                           |

## What Agent Harbor delegates and what it keeps

GuiAssert is **mechanism**: it does what it is asked, reports exactly what
happened, and refuses what it cannot do faithfully. Agent Harbor is **policy**.

| Delegated to GuiAssert                                                                                                                       | Kept by Agent Harbor                                                                                                                                                                                 |
| -------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Display, window and application enumeration                                                                                                  | **Session lifecycle policy**: when a desktop session exists, for which task, under which name, how long it lives, when it is torn down, how it binds to an agent or executor                         |
| Screenshots and recordings of a display, window or region, to a given path                                                                   | **Grants**: which agent may use which session, application or verb; approval flows; who may watch a session                                                                                          |
| OCR with word boxes                                                                                                                          | **MCP**: the server, tool definitions and descriptions, and the mapping from tools to verbs                                                                                                          |
| Accessibility tree reads, element search, element actions, waits                                                                             | **Archive storage**: where captures go after GuiAssert writes them, retention, upload, manifests                                                                                                     |
| Pointer and keyboard synthesis; window focus and bounds                                                                                      | **Encryption** of stored artifacts                                                                                                                                                                   |
| Application launch into a session and quit                                                                                                   | **Budgets**: rate limits, capture counts, durations, quotas (GuiAssert offers only deadlines)                                                                                                        |
| Off-screen sessions (headless compositor, virtual display, isolated login session, separate Windows desktop) and their loopback VNC endpoint | **Masking and redaction** of sensitive regions and text before any capture or OCR result leaves Agent Harbor                                                                                         |
| Capability and permission probes                                                                                                             | Remote view and human intervention (wayvnc/noVNC, RustDesk), login sessions and agent-owned browser profiles, screen-reader speech capture, the script runner, and the tree-then-OCR fallback policy |

Two consequences shape the binding:

- **Artifacts always land where Agent Harbor says.** Every capture verb takes a
  required `--out`; the binding passes a path inside the artifact directory
  Agent Harbor owns, reads the result from there, and applies its masking,
  encryption and archive policy to that file before anything else sees it.
  GuiAssert keeps no capture archive.
- **Secrets are not echoed.** The contract's `type` verb reports a length, never
  the characters. The binding sends typed text on standard input on both
  transports, never in `argv` (see
  [Inputs that differ between transports](#inputs-that-differ-between-transports)).
  Agent Harbor's own `type` output follows the same rule when the GuiAssert
  substrate is selected.

## Transports

The binding speaks the **same argv** over two transports and parses the same
envelope from each:

| Transport | How a verb runs                                                                                                                                                                        | Where the envelope is                                                                                                                     |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| **cli**   | spawns `guiassert --contract 1 [global flags] <verb> …` as a child process                                                                                                             | the child's stdout (exactly one line); the process exit code equals `error.code` (0 on success)                                           |
| **serve** | one `guiassert serve --stdio` child per Agent Harbor process, or a connection to `guiassert serve --listen unix:<path>`; each verb is a `{"v":1,"id":…,"op":"run","argv":[…]}` request | the request's terminal `result` message: `result.exit` is the exit code, `result.envelope` the envelope, byte-identical to the CLI's line |

- The **cli** transport is the default. It suits one-shot `ah desktop`
  commands, and it needs no process to outlive the command.
- The **serve** transport is selected for long-running users: the desktop MCP
  server, `ah desktop run-script`, `capture-pass`, and any caller that streams
  (`record` progress, `wait` polls, `watch`), cancels a running verb, or wants a
  session whose lifetime is bound to the connection (`--lifetime owner`). Over
  `--stdio` the daemon is a child of the Agent Harbor process; when that process
  exits, stdin reaches EOF and the daemon shuts down, cancelling in-flight
  requests and stopping the sessions it owns.
- On start the daemon writes a `ready` line before reading anything. The
  binding reads it, then sends `hello` with `contract: [1]` (see
  [Contract version](#contract-version)) before the first `run`. The binding
  starts the daemon as `guiassert --contract 1 [--state-dir D] serve --stdio`,
  so a binary of another major refuses to start with its
  `contract-unsupported` envelope instead of a `ready` line.
- Every `run` carries the same argv the CLI transport would spawn
  (`--contract 1`, `--state-dir`, `--session`, `--timeout-ms`, then the verb),
  and secrets travel in the request's `stdin` key, so the two transports send
  one invocation.
- The binding matches results to requests by `id`; results may arrive out of
  order across sessions. It ignores unknown keys and unknown event types
  (minor contract versions add them).
- A `protocol-error` message, a daemon that exits, or a stream that ends
  without the request's `result` leaves the outcome unknown (see the error
  table). The binding then restarts the daemon for the next request; it does
  not replay the lost one.
- The socket transport is owner-only (mode 0600, peer uid checked by
  GuiAssert). Contract 1 has no network transport; a remote desktop is reached
  through Agent Harbor's own transport (SSH or its own daemon on that host),
  never by exposing the socket.

## Verb mapping

Every operation of the native desktop provider maps onto one GuiAssert verb.
The seam is the platform-dispatch layer the per-verb commands already go
through: `crates/ah-cli/src/use_cmd/desktop/provider.rs` (`fetch_tree`,
`perform_action`, `focus_element`, `type_text`, `press_key`, `click_at`,
`scroll_at`, `drag`, `list_apps`, `list_windows`) and the capture, OCR and
session entry points in `capture.rs`, `ocr.rs`, `doctor.rs` and `session.rs`.
When the GuiAssert substrate is selected, each of them calls the binding
instead of its native branch; the command code and the MCP server stay as they
are.

| Agent Harbor operation (CLI / MCP)                                        | GuiAssert verb and flags                                                                                | Notes                                                                                                                                                                                                                                                       |
| ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `doctor` / capability checks                                              | `version`, `capabilities --probe`, `permissions`                                                        | Agent Harbor's stable feature keys are derived from `capabilities.features` (see [Roles and capability names](#roles-and-capability-names)); `--request-permissions` → `permissions --request accessibility`                                                |
| `session new` / `with_desktop_new` (☐ MCP tool)                           | `session-start --kind <kind> [--name <n>] [--width W --height H] [--vnc] [--lifetime detached\|owner]`  | `--kind` follows `AH_DESKTOP_SESSION_BACKEND`: `real` (the Linux default) → `headless`, `macos-isolated` → `isolated`, `local` (the macOS default) → the reserved `host` session (no start)                                                                 |
| `session list` / `with_desktop_list` (☐ MCP tool)                         | `session-list`                                                                                          | Agent Harbor joins each `Session` with its own registry record (owner, task, remote view)                                                                                                                                                                   |
| `session kill` / `with_desktop_kill` (☐ MCP tool)                         | `session-stop <id>`                                                                                     | `host` is never stopped                                                                                                                                                                                                                                     |
| session status / reconciliation                                           | `session-info <id>`                                                                                     | `state: "error"` with `stateReason` → the session is reported dead, never running                                                                                                                                                                           |
| `launch` / `desktop_launch`                                               | `app-launch --session <id> [--wait-window-ms N] -- <argv…>`                                             | Agent Harbor still decides the argv and environment additions (for example the Chromium accessibility switches)                                                                                                                                             |
| `list-apps` / `desktop_list_apps`                                         | `apps`                                                                                                  |                                                                                                                                                                                                                                                             |
| `windows` / `desktop_windows` (`--app`, `--focused`, `--workspace`)       | `windows [--app <name>]`                                                                                | `--focused` (`Window.focused`) and `--workspace` (`Window.document`, C4, or the title) are filters Agent Harbor applies                                                                                                                                     |
| `focus <window>` (window)                                                 | `window-focus <window-id>`                                                                              |                                                                                                                                                                                                                                                             |
| `tree` / `desktop_get_tree` (`--app`, `--max-depth`)                      | `tree (--app <name> \| --pid N \| --focused) --depth N`                                                 | No `--app` → `--focused`; roles in Agent Harbor's spelling ([Roles and capability names](#roles-and-capability-names))                                                                                                                                      |
| `find` / `desktop_find_elements` (`--role`, `--name`, `--state`, `--app`) | `find [--app] [--role r] [--name-contains s --ignore-case] [--state s]…`                                | Agent Harbor's `--name` is a case-insensitive substring match (C13); `--role` is Agent Harbor's role name, sent as the GuiAssert role(s) it stands for                                                                                                      |
| `element <path>` / `desktop_get_element`                                  | `element <path>`                                                                                        |                                                                                                                                                                                                                                                             |
| `text <path>` / `desktop_get_text`                                        | `element <path>`                                                                                        | the first non-empty of `Node.text` (C2), `value`, `name`                                                                                                                                                                                                    |
| `wait <condition>` / `desktop_wait`                                       | `wait --element <filter> --wait-ms N`                                                                   | `--timeout` seconds → `--wait-ms`                                                                                                                                                                                                                           |
| `action <path> <name>` / `desktop_do_action`                              | `element-action <path> <action> [--value v]`                                                            | `click`/`activate` → `press`; `set_value` → `set-value`; `clear` → `set-value --value ""`; `select`, `expand`, `scroll` → `select`, `expand`, `scroll-to-visible`                                                                                           |
| `focus <path>` / `desktop_focus`                                          | `element-action <path> focus`                                                                           | GuiAssert focuses the element's window, then the element (on GTK 4, which has no AT-SPI focus mechanism, by a click into an editable text field, never when the field is scrolled out of view or covered); exit 5 unless the element then reports `focused` |
| `type <text>` / `desktop_type`                                            | `type --stdin` (the text on stdin: the CLI child's pipe or serve's `stdin`, C14)                        | Cadence presets: see [Inputs that differ between transports](#inputs-that-differ-between-transports)                                                                                                                                                        |
| `key <combo>` / `desktop_key`                                             | `key <combo>`                                                                                           | Agent Harbor's key names and modifier aliases are translated to GuiAssert's key table                                                                                                                                                                       |
| `click <x> <y>` / `desktop_click` (`--button`, `--modifiers`)             | `click --at x,y [--button b] [--count N] [--modifiers m,…]`                                             | `--button double` → `--button left --count 2`                                                                                                                                                                                                               |
| `desktop_mouse_move` (☐ MCP tool)                                         | `move --to x,y`                                                                                         |                                                                                                                                                                                                                                                             |
| `scroll` / `desktop_scroll` (`--x`, `--y`, `--direction`, `--amount`)     | `scroll --at x,y --dx N --dy N --unit pixel`                                                            | `up`/`left` negate the amount on the matching axis; on a notch-only input backend, `--unit line` (see [Scroll units](#scroll-units))                                                                                                                        |
| `drag` / `desktop_drag` (`--from`, `--to`)                                | `drag --from x,y --to x,y`                                                                              |                                                                                                                                                                                                                                                             |
| `screenshot` / `desktop_screenshot` (`--region`, `--app`, `-o`)           | `screenshot --out <path> [--region x,y,w,h \| --window <id>]`                                           | `x1,y1,x2,y2` → `x,y,w,h`; `--app` resolves to a window through `windows`                                                                                                                                                                                   |
| `record --duration` / `desktop_record`                                    | `record --out <path> --duration-ms N`                                                                   |                                                                                                                                                                                                                                                             |
| `record-start` / `record-stop`                                            | `record-start --out <path>`, `record-stop <recording-id>`                                               | Recording ids replace today's single host-global recording; `record-stop` without an id stops the session's only recording in progress (from `recordings`)                                                                                                  |
| `ocr` / `desktop_ocr` (`--region`, `--app`)                               | `ocr (--region x,y,w,h \| --window <id> \| --display <id>) --out <path> --lang eng`                     | No `--region` / `--app` → `--display <primary id>` (from `displays`; GuiAssert's `ocr` requires a target); Tesseract `eng` stays the version-1 language ([Computer-Use.md § OCR Engine](Computer-Use.md#ocr-engine))                                        |
| `capture-pass`                                                            | `windows` (probe), `key` / `type` / `click` / `element-action` (steps), `screenshot --region` (capture) | The plan, settling rule, frame validation and manifest stay in Agent Harbor; the focused window's bounds, cut to the displays, are the region                                                                                                               |
| `run-script`                                                              | the routed MCP tool verbs above, over serve                                                             | The script runner, its `desktop` API and the artifact manifest stay in Agent Harbor (see [Routed in GA5a](#routed-in-ga5a))                                                                                                                                 |
| tree-then-OCR fallback (`VisualFallback`)                                 | `element` / `tree`, then `ocr`                                                                          | GuiAssert supplies both stages; the fallback decision stays in Agent Harbor                                                                                                                                                                                 |
| screen-activity change detection and pixel window detection               | `vision-compare --tiles 4x4`, `vision-segment`, `vision-windows [--ocr]`                                | Session-less; the threshold and keyframe rule stay in Agent Harbor (see [Vision verbs](#vision-verbs))                                                                                                                                                      |

### Sessions

Agent Harbor's session model ([Computer-Use.md § Desktop Session Object](Computer-Use.md#desktop-session-object))
stays Agent Harbor's. With the GuiAssert substrate selected:

- `ah desktop session new` still allocates the Agent Harbor `sessionId`, the
  registry entry and the `DesktopSession` metadata, and still runs Agent
  Harbor's lifecycle host process, which now owns only policy: the idle
  reaper (`--idle-timeout`), owner tracking for implicit resolution and
  `attach`, and teardown of the remote view. The `session new` process starts
  the desktop with `session-start --kind <kind> --lifetime detached --name
<sessionId> [--width W --height H] [--scale S] [--vnc]` (the kind mapped in
  the table above; `--width`, `--height`, `--scale` and `--vnc` are `session
new` options honoured on this substrate only), checks that GuiAssert
  answered with that id, `running`, and a VNC endpoint on loopback only (any
  other host stops the session and fails), then spawns the lifecycle host
  (`internal-session-host --guiassert-session <id>`), which registers the
  session. A start the host does not take over is stopped again. The
  registry entry's `rpc_endpoint` is `guiassert:<Session.id>` and its
  `profile` is `guiassert`. Every way the host's loop ends (`session kill`,
  the idle reaper, `SIGTERM`, a removed entry, or GuiAssert no longer knowing
  the session, checked every 5 s) removes the entry, tears down the remote
  view and runs `session-stop`. The nested sway, private D-Bus and AT-SPI
  bootstrap (`LinuxSubstrate`) and the WebDriver service are GuiAssert's
  session host's job and are not started by Agent Harbor. A `local` session
  is GuiAssert's `host` session (never stopped; its verbs report `host` as
  the session id), and `AH_DESKTOP_SESSION_BACKEND=mock` is refused.
- A host that dies without running its loop's end (`SIGKILL`, a crash) would
  leave a `detached` GuiAssert session with nothing to stop it, because the
  registry drops a dead host's entry silently. So the process responsible for
  stopping the session records itself in an **owner record**
  (`guiassert-ah/owner-<sessionId>.json`, in the private directory described
  under human cadence: the Agent Harbor and GuiAssert session ids and the
  owner's pid and start time): `session new` right after `session-start`,
  and the host, before it registers, in its place. A record whose process is
  gone is an orphan: `session list`, `session new` and `session kill` (which
  already sweep orphaned remote views) stop its desktop with the same
  reconciled `session-stop`, then forget the record, the remembered pointer
  and the metadata. A record goes only once its desktop is known stopped;
  with no orphan no GuiAssert process is started, so the native substrate
  pays nothing.
- `session list` joins every registry entry with `session-list`; `session
info` reads `session-info` (and, for a running session, the unprobed
  `capabilities` of the session, listing `degradedFeatures`). A session's
  `state` is GuiAssert's reading: `running` is `ready` (`degraded` when
  `tree-read`, `keyboard-input`, `pointer-input` or `display-capture` is
  `degraded` or `unavailable`), `error` is `dead`, and a stopped or vanished
  one is `stopped`. The record carries GuiAssert's `Session` as `guiassert`
  (its displays, `env`, `envUnset` and loopback `vnc`).
- `session kill` stops the desktop through GuiAssert before it signals the
  lifecycle host, whichever substrate the command selected (the registry
  entry records that GuiAssert owns the desktop): `session-stop`, an already
  gone session counting as stopped, an outcome-unknown answer reconciled with
  `session-info`, and one retry with `--force`; a desktop that cannot be
  stopped keeps its registry entry. `attach`, `shell`, `bind` and `show` read
  and write only Agent Harbor's registry and metadata and run unchanged;
  `restart-appium` is refused (there is no Appium server).

#### The session registry and GuiAssert's state directory

The two hold different facts and neither copies the other. Agent Harbor's
registry (`ah_automation_sessions`, under the automation-session runtime
directory) is the authority for which Agent Harbor sessions exist, their
friendly names, owners and idle policy; it is what `--session`, friendly
names, `attach`, the process-tree owner walk and the unique-session fallback
resolve against. GuiAssert's state directory (`AH_GUIASSERT_STATE_DIR`, by
default `guiassert/` under Agent Harbor's desktop session metadata directory)
is the authority for the state of each desktop and recording; Agent Harbor
reads it only through GuiAssert's verbs. A verb's session is resolved in this
order: `--session`, else `AH_DESKTOP_SESSION` — a registry id or friendly name
becomes the GuiAssert session its entry names, any other value is passed
through as a GuiAssert session id (so `host` and sessions Agent Harbor did not
start can be named, and an unknown name is GuiAssert's session-gone error);
otherwise the registry's default resolution over GuiAssert-backed entries
only; otherwise `host`. A resolved entry is touched, which keeps the idle
reaper away from a session in use. Agent Harbor's owner records (above) are a
third, private store: they hold only which process has to stop each desktop
it started, and never a copy of either side's state.

- `displayHandle` and `accessibilityHandle` are filled from `Session.env`
  (`WAYLAND_DISPLAY` / `DISPLAY`, the session bus and AT-SPI bus addresses);
  `state: degraded` is Agent Harbor's reading of a `running` session whose
  `capabilities --session` reports a needed feature as `degraded` or
  `unavailable`.
- Sessions owned by an agent process (`ah agent start --with-desktop`) use the
  serve transport with `--lifetime owner`: the `ah agent start` process (which
  spawns the agent and waits for it) runs `session-start --kind <kind>
--lifetime owner --name <sessionId>` on a `guiassert serve --stdio` daemon
  that is its own child (never a shared daemon or `AH_GUIASSERT_SOCKET`), and
  refuses a session GuiAssert reports with another lifetime. The session ends
  with the process three ways: an orderly end (the agent exits, an error
  unwinds) removes the registry entry, runs the reconciled `session-stop` and
  shuts the daemon down; a `SIGKILL`ed process closes the daemon's standard
  input, and GuiAssert stops the connection's owner sessions (GuiAssert spec
  §8.7); and if the daemon dies with it before it can, the process's owner
  record makes the desktop an orphan for the next sweep. The registry entry is
  this process's (never idle-reaped), with the same `profile` and
  `rpc_endpoint` as a `session new` entry, and the `DesktopSession` metadata
  is written as for `session new`. The agent receives `Session.env`, and
  Agent Harbor's targeting variables (`AH_DESKTOP_SESSION`,
  `AH_DESKTOP_SUBSTRATE=guiassert`, and the registry, metadata and GuiAssert
  state directories, pinned because `Session.env` replaces `XDG_RUNTIME_DIR`),
  in its environment and in its desktop MCP server's; `Session.envUnset`
  (change request C6) is removed from the agent's command on both Linux
  launch paths that keep the session (the namespace sandbox and spawn+wait).
  `AH_DESKTOP_SESSION_BACKEND=local` attaches to `host` (never stopped), and
  `mock` is refused, as for `session new`.
- Remote view stays Agent Harbor's: its wayvnc and RustDesk providers attach
  to the display named by `Session.env`, exactly as they attach to the native
  session's display today. GuiAssert's optional loopback `Session.vnc` endpoint
  may back the wayvnc provider later; it is not required.
- The headless display that `crates/ah-cli/src/display_session.rs` provides for
  Electron browser automation is not an `ah desktop` session and is out of
  scope here; it can move onto `session-start --kind headless` once Linux
  parity holds.

### Routed in GA3

GA3 routes this subset, and nothing else, through the binding:

- **CLI verbs:** `tree`, `find`, `element`, `text` and `wait` (through
  `provider::fetch_tree`, a `tree` read that Agent Harbor's own filters then
  search, so the command code is unchanged), `action` and `focus`
  (`element-action`), `type`, `key`, `click`, `scroll`, `drag`, `windows`,
  `list-apps`, `launch` (`app-launch`), `screenshot`, `record` (blocking),
  `ocr` and `doctor`. `screenshot` and `record` print Agent Harbor's usual
  capture manifest; `ocr` prints the native `OcrResult` shape with every box in
  **desktop** coordinates.
- **MCP tools:** `desktop_get_tree`, `desktop_find_elements` (the `find` verb,
  `--name-contains --ignore-case`), `desktop_get_element`, `desktop_get_text`,
  `desktop_do_action`, `desktop_focus`, `desktop_type` (the result reports the
  length, not the text), `desktop_key`, `desktop_click`, `desktop_list_apps` and
  `desktop_windows`, over the serve transport by default. Any other tool is
  refused by name.
- **Refused in GA3, routed in GA5a:** the session lifecycle, `record-start`,
  `record-stop`, `capture-pass`, `run-script`, `--cadence` and `--motion`
  (next section).

### Routed in GA5a

GA5a steps 1–3 route the rest of the verbs that need a desktop:

- **Session lifecycle** (`session new` / `list` / `info` / `kill`, with the
  lifecycle host as policy host): [Sessions](#sessions).
- **Recordings by id:** `record-start [--session S] [-o PATH]` prints the
  GuiAssert recording id; `record-stop [ID] [--session S]` stops that one, or
  the session's only recording in progress (GuiAssert's `recordings` is the
  record; two in progress must be named, and a recording of another session is
  refused), and prints Agent Harbor's capture manifest with the duration and
  frame count GuiAssert measured from the finalized file (C12).
- **`capture-pass`** runs Agent Harbor's pass (plan, resets, settling, screen
  identity, blank-frame rejection, staging and manifest) over GuiAssert's
  primitives on the serve transport: the preflight is `session-info` (not
  `running` or gone is `display-gone`) and the unprobed `capabilities`
  (`display-capture` and `region-capture` must not be `unavailable`); the
  steps are `key`, `type` (on standard input), `click` and `element-action`;
  the probe is the focused window of `windows`; the capture is `screenshot
--region` of that window cut to the displays (or the display with
  `--full-screen`).
- **`run-script`** keeps Agent Harbor's runner (Node.js, the `desktop` API,
  the artifact manifest). The script's `desktop` calls travel as NDJSON over a
  Unix socket in a private (0700) directory to the `ah` process, which runs
  each through the same routed MCP tool executor the desktop MCP server uses,
  over serve; a script therefore reaches exactly the MCP surface, and a
  screenshot name must be a plain file name inside the artifact directory.
  Each connection's peer must be this user (`SO_PEERCRED`), a second guard
  behind the directory's mode, and a request line is at most 2 MiB. The
  bridge is Unix-only; elsewhere `run-script` is refused on this substrate.
  Element paths are GuiAssert's (as `find` reports them) and `findElements`
  takes `role` / `name` / `state` / `app`; an XPath query, the native Appium
  API's, is refused.
- **`--new`** (on `run-script` and every verb that has it) asks the native
  lifecycle for a fresh session; on this substrate it is refused up front
  with a clear error, never ignored: start the session with `session new`
  and pass it with `--session` or `AH_DESKTOP_SESSION`.
- **Human cadence:** [Inputs that differ between
  transports](#inputs-that-differ-between-transports).
- **Agent-owned sessions** (`ah agent start --with-desktop`):
  [Sessions](#sessions).
- **Still refused, not run natively:** `session restart-appium` (no Appium
  server), `webdriver-run`, and `internal-session-host` without
  `--guiassert-session`.

Not delegated, and therefore unmapped: remote view (`session remote-view …`,
wayvnc/noVNC/RustDesk providers; the session only reports its loopback VNC
endpoint, `Session.vnc`), `login-session` and browser profiles, screen-reader
speech capture (`sr-*`), the script runner (it calls the verbs above), and the
`webdriver-run` helper, which GuiAssert's own session host replaces when the
substrate is selected.

### Vision verbs

GA4 types the three vision verbs on both transports:
`GuiAssert::vision_compare` (`vision-compare <a> <b> [--tiles GXxGY]`),
`vision_segment` (`vision-segment (<video> | --frames <dir>) [--fps F]
[--scale-width W] [--threshold T]`) and `vision_windows`
(`vision-windows <image> [--ocr]`). They touch no session, so the binding never
sends `--session` with them, even from a session-bound handle (GuiAssert refuses
it). Their running time grows with their input, so when neither the caller nor
`AH_GUIASSERT_TIMEOUT_MS` sets a deadline they run under the binding's own
`--timeout-ms` of 120 000. Image paths beginning with `-` are passed as `./-…`
so GuiAssert does not read them as flags. Images of different sizes are
GuiAssert's `bad-args` (it never resizes), which the binding reports as an
invalid request.

The Screen Activity Archive's layer-1 building blocks
([Screen-Activity-Archive.md § Layer 1](../Screen-Activity-Archive.md#layer-1-capture-building-blocks))
consume them through the binding, in `crates/ah-screen-activity`:

- **Change detection** (`ChangeDetector`): a frame is a new state when
  `1 - SSIM` of the most-changed cell of a 4x4 `vision-compare --tiles` grid,
  against the last keyframe, exceeds the threshold (the rule `vision-segment`
  applies between frames). A first frame and a frame whose size differs from
  the keyframe's are new states without a comparison. The default threshold is
  0.1, kept after SDS14 measured the archive's capture cost
  ([Screen-Activity-Archive.md § Capture cost](../Screen-Activity-Archive.md#capture-cost-sds14)),
  which also found that `guiassert serve` keeps memory per request, so a
  capture loop restarts it after a bounded number of requests; a recording
  is split under the same threshold with `vision-segment` (`segment_states`).
- **Pixel window detection** (`detect_windows`): `vision-windows`, with its
  image-pixel boxes mapped to desktop coordinates through the capture's
  `ImageRef` (`desktop = origin + image / scale`).
- **Accessibility snapshot** (SDS15, `ah desktop snapshot`): `windows`,
  `tree --window <id>` (with a deadline), `screenshot --window <id>` and
  `ocr --image` through `GuiAssertSource`, with every exclusion applied in
  Agent Harbor before the result leaves the building block; the live forms of
  change and window detection run over its redacted frames
  (`RedactedChangeDetector`, `detect_windows_redacted`)
  ([Screen-Activity-Archive.md § Capture building blocks as implemented (SDS15)](../Screen-Activity-Archive.md#capture-building-blocks-as-implemented-sds15)).
  GuiAssert writes captures to a path, so the building blocks stage them only
  in a memory-backed directory and point GuiAssert's `TMPDIR` there. The
  contract's `Window` has no capture-protection field
  ([issue](../../issues/2026-10-27-guiassert-contract-has-no-capture-protection.org)).

The threshold, the keyframe rule and the coordinate mapping are Agent Harbor
policy; every pixel computation is GuiAssert's. Agent Harbor has no native
SSIM or window detection, so these building blocks need the GuiAssert binary
whichever `--substrate` `ah desktop` itself uses, and the switch-over removes
nothing from them.

### Scroll units

Agent Harbor's scroll amounts (`ah desktop scroll --amount`, `desktop_scroll`)
are pixels, and the binding sends them as `scroll --unit pixel`. GuiAssert's
`linux-xtest` input backend (any X11 session, Xvfb included) refuses that with
exit 4 / `unsupported-option`, because the X core protocol scrolls by wheel
notches only. Before the first pixel scroll for a session the binding therefore
reads the input backend GuiAssert selected for it (`capabilities`, unprobed,
`selected.input`) and remembers it for that session, forgetting it after a
failed scroll. On a notch-only backend (`linux-xtest`) it sends the scroll as
`--unit line`, converting at 15 logical pixels per notch: the conventional
Wayland axis value of one wheel click, which GuiAssert's Wayland backends send
per notch. Each axis rounds to the nearest notch and keeps its sign, and a
non-zero amount is at least one notch. If the backend cannot be read, the
scroll is sent unchanged and GuiAssert's own answer reaches the caller. The
sign convention needs no translation: Agent Harbor negates the amount for `up`
and `left`, and GuiAssert scrolls down and right for positive values.

### Roles and capability names

`ah desktop`'s output contract stays Agent Harbor's on both substrates, so the
binding translates GuiAssert's vocabulary where Agent Harbor documents its own
(`crates/ah-desktop-guiassert/src/mapping.rs`, `substrate.rs`):

- **Roles** are Agent Harbor's AT-SPI spellings ([Computer-Use.md § macOS
  specifics](Computer-Use.md#macos-specifics)), as the native macOS reader
  already produces: `window` → `frame`, `button` → `push button`, `checkbox`
  → `check box`, `radio` → `radio button`, `text-field` / `text-area` →
  `text` (a protected field → `password text`), `menu-item` → `menu item`,
  `list-item` → `list item`, `row` → `table row`, `cell` → `table cell`,
  `tab` → `page tab`, `tab-list` → `page tab list`, `tree-item` → `tree
item`, `combo-box` → `combo box`, `scroll-area` → `scroll pane`, `toolbar`
  → `tool bar`, `group` → `panel`; the other roles are spelled alike, and
  `unknown` keeps the platform's role name (`Node.nativeRole`). Paths and
  states stay GuiAssert's (a path is only handed back to GuiAssert). A
  `--role` filter is Agent Harbor's role name; the MCP `desktop_find_elements`
  sends the GuiAssert role(s) it stands for and keeps exactly the nodes whose
  translated role matches, as the CLI's `find` filter over the mapped tree
  does.
- **`doctor --json`** reports Agent Harbor's stable feature keys
  ([Computer-Use.md § Capability Discovery](Computer-Use.md#capability-discovery)),
  each from the GuiAssert features it needs, the worst state winning with its
  reason as `reasonCode`: `tree.read` ← `tree-read`; `tree.write` ←
  `element-actions`, `pointer-input`, `keyboard-input`; `screenshot` ←
  `display-capture`, `window-capture`, `region-capture`; `recording` ←
  `recording`; `ocr` ← `ocr`, `display-capture`. The features Agent Harbor
  implements itself on both substrates (`script`, `screen_reader`,
  `remote_view`, `browser_profile_login`) come from Agent Harbor's own probes,
  and GuiAssert's own features follow as `guiassert.<feature>` for
  diagnosis. GuiAssert's `supported` and `available` are both `available`, so
  every entry that is not `available` carries a `reasonCode`.
- **JSON results:** the `--json` result of `launch`, `type`, `key`,
  `click`, `scroll`, `drag`, `action` and `focus` carries the `data` fields
  the native verb reports, beside GuiAssert's own report (`app` / `window`,
  `input`, `element`). The shared fields are listed in
  [CLI/desktop.md § JSON results](../CLI/desktop.md#json-results). `launch`
  reports `launch_method: "guiassert"`, and `type` reports the text's
  `length` and never the text.
- **Not imitated:** the native reader's `desktop frame` root of `tree`
  without `--app` (the substrate reads `--focused`, per the `tree` row), the
  native implementation details in the verbs' JSON (`provider`,
  `injectionPoint`, the native `launch_method` values, `tree_confirmed`), and
  the tree-derived fields of a native `list-apps` entry (`role`, `states`,
  `childCount`; GuiAssert lists processes). The native e2e tests that assert
  them run only on the native substrate (GA5a).

### Coordinates

All GuiAssert desktop coordinates are the session's global **logical**
coordinates (GuiAssert spec §5); OCR word boxes and vision results are in
**image pixels** of the captured file, and each `ImageRef` carries `origin` and
`scale`. The binding converts OCR boxes to click coordinates with
`desktop = origin + image / scale` and never guesses a scale. This replaces the
native Linux OCR path, whose boxes are relative to the cropped region and are
not click coordinates.

Agent Harbor's region syntax (`x1,y1,x2,y2`) is converted to the contract's
`[x, y, w, h]` at the binding; a degenerate region is rejected by Agent Harbor
before any verb runs.

### Contract changes Agent Harbor depends on

The review of GuiAssert spec §5–§8 against the operations above (2026-10-20)
recorded seventeen change requests in GuiAssert's ledger, under milestone GS0's
Outstanding Tasks. GuiAssert GS2.1 accepted all seventeen, C17 included, and
froze them into contract `guiassert-desktop/1.0` (GuiAssert spec §7.7); the
fixture implements each of them. The binding relies on them as follows. A
platform backend that implements a request only partly still holds up that
platform's GS15 switch-over.

| Request | Change                                                                                 | Used by                                                 |
| ------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| C1      | `Node.bounds` in desktop coordinates                                                   | element-centre clicks, `capture-pass`                   |
| C2      | `Node.text`                                                                            | `text` / `desktop_get_text`, the tree-then-OCR fallback |
| C3      | protected fields report no `value` / `text`                                            | every tree read after typing a secret                   |
| C4      | `Window.document`                                                                      | `windows --workspace`, the GUI launchers                |
| C5      | `App.accessible`                                                                       | `list-apps` / `desktop_list_apps`                       |
| C6      | `Session.envUnset`                                                                     | agent-owned sessions, remote view                       |
| C7      | closed `capabilities` feature vocabulary, `--session`, `details.feature` on exit 4 / 6 | `doctor`, the missing-capability error payload          |
| C8      | the published `key` table                                                              | `key` / `desktop_key`                                   |
| C9      | a dead session host answers exit 4 / `session-not-running`                             | session reconciliation                                  |
| C10     | `session-start` returns `running`; `name-in-use`                                       | `session new`                                           |
| C11     | `app-launch` timeout keeps the pid; `--env`                                            | `launch` / `desktop_launch`                             |
| C12     | recording metadata measured from the finalized file                                    | `record`, `record-stop`                                 |
| C13     | case rules and `--ignore-case` for `find`; exact `--app` with an ambiguity error       | `find`, `tree --app`, `wait`                            |
| C14     | `type --stdin`, `element-action --value-stdin`                                         | secrets on the CLI transport                            |
| C15     | no captured content on stderr or in events; every written frame reported               | masking, encryption and retention                       |
| C16     | `set-value` with an empty value clears                                                 | `action clear`                                          |
| C17     | `drag --path` waypoints (a 1.x addition)                                               | human-cadence drags                                     |

## Error mapping

The binding branches on the frozen **exit code** (and, where noted, on the
machine-readable `reason`), never on `message` text. `message` and `remedy` are
carried through to the user unchanged.

| Exit / transport outcome                                                                                                                                        | Agent Harbor `DesktopError`                                                                                                                                        |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 0 with an `ok: true` envelope                                                                                                                                   | success                                                                                                                                                            |
| 1 `internal`                                                                                                                                                    | internal error (a GuiAssert defect; reported with the envelope)                                                                                                    |
| 2 `bad-args`                                                                                                                                                    | invalid request; with reason `contract-unsupported`, a contract mismatch (see [Contract version](#contract-version))                                               |
| 3 `not-found`                                                                                                                                                   | not found, by `reason`: `session` → the desktop session is gone; `element` → no element at that path; `window` / `app` / `display` / `recording` / `file` likewise |
| 4 `backend-unavailable`                                                                                                                                         | capability unavailable, naming the feature (Computer-Use.md requires the missing capability in the payload); reason `session-not-running` → the session is dead    |
| 5 `backend-error`                                                                                                                                               | operation failed; reason `stale-path` → the element changed since it was read (re-read the tree); `busy` → retried once after a short delay, then operation failed |
| 6 `permission-denied`                                                                                                                                           | permission missing (`remedy` names the permission, the identity that needs it and the settings path)                                                               |
| 7 `timeout`                                                                                                                                                     | timed out: `condition-not-met` → the wait condition never held; `deadline` → the verb ran out of time                                                              |
| 8 `cancelled`                                                                                                                                                   | cancelled (by Agent Harbor's own cancel, a signal or a daemon shutdown)                                                                                            |
| cli: the `guiassert` binary is missing or not executable                                                                                                        | capability unavailable, naming `guiassert`                                                                                                                         |
| cli: killed by a signal, no envelope, or an envelope that is not one line of JSON                                                                               | internal error                                                                                                                                                     |
| cli: the child has not exited by the client deadline (the verb's `--timeout-ms` plus a grace); it is killed and reaped                                          | **state unknown**: the verb may or may not have run                                                                                                                |
| cli: stdout larger than the 64 MiB envelope bound, or still held open by a process the verb started after the child exited                                      | internal error                                                                                                                                                     |
| serve: the daemon cannot be started, or the socket is unreachable                                                                                               | capability unavailable, naming `guiassert serve` — nothing ran                                                                                                     |
| serve: `protocol-error`, the daemon exits, the stream ends (or carries a line over 64 MiB) before the request's `result`, or no `result` by the client deadline | **state unknown**: the verb may or may not have run                                                                                                                |
| any code outside 0–8                                                                                                                                            | internal error                                                                                                                                                     |
| an exit code that disagrees with the envelope (`ok` flag or `error.code`), or a `data` object that lacks a documented key                                       | internal error: neither is trusted                                                                                                                                 |

**State unknown is deliberate.** Once a request has reached the daemon, a
broken stream does not tell the caller whether the verb ran. An input verb is
never retried on it (a click must not be delivered twice); a session verb is
reconciled with `session-info` / `session-list` before anything destructive is
done.

`busy` is the only outcome the binding retries on its own, because it means
GuiAssert refused to start the verb (its per-session lock was held), not that
the verb partly ran.

## Inputs that differ between transports

- **Typed text.** Typed text must never appear in `argv`, which other local
  users can read through the process table. The binding sends every `type` as
  `type --stdin` and every `set-value` as `element-action <path> set-value
--value-stdin` (change request C14, in contract 1.0): on the CLI the text is
  written to the child's stdin pipe, and over serve it is the `run` request's
  `stdin` key on the daemon's private stdin pipe. Agent Harbor cannot tell a
  secret value from any other, so it treats every value as one. The binding never
  falls back to `argv` or to a text file.
- **Human cadence** ([Computer-Use.md § Tier 2.5](Computer-Use.md#tier-25-human-cadence-options)).
  Agent Harbor generates the timing and the motion path (the shared
  `ah-automation-pacing` presets); GuiAssert delivers them. Cadenced typing
  (per-character `type` and `key BackSpace` for typo-and-correct) and curved
  pointer motion (a series of `move` before `click`) are composed from per-step
  requests, and a curved drag is one `drag --path` (change request C17) with
  `--duration-ms` the path's sampled duration. They are therefore supported
  only over serve, where ordering per session is guaranteed and a request
  costs no process start, so a `type --cadence`, `click --motion` or `drag
--motion` command uses serve unless `AH_GUIASSERT_TRANSPORT` says otherwise.
  On the CLI transport a cadence or motion option is refused (`strict`) or
  ignored with a warning (`best_effort`, and always for motion, which has no
  `backend` field), as the cadence `backend` field already defines. Typing is
  one `type --stdin` per character with the sampled inter-keystroke delay
  (plus the word and punctuation pauses); a sampled typo is another character
  of the same class, the delay and a `key BackSpace`. A click's approach is a
  `move` per path point, sent at the point's own time and kept on the
  desktop, then the `click` at the requested point. GuiAssert reports no
  pointer position, so a motion starts where Agent Harbor last put the
  pointer in that session (remembered in Agent Harbor's private GuiAssert
  directory, `guiassert-ah/` under the desktop session metadata directory,
  created `0700` and used only when it is a directory this user owns, since
  one-shot commands are separate processes; forgotten when the session
  ends) or at the centre of the primary display; the missing query is a
  request in GuiAssert's ledger (GS15). The jitter, typos and paths are
  sampled from a non-cryptographic generator: they are timing, never
  secrets.
- **`--lifetime owner`** sessions exist only over serve; on the CLI the binding
  always starts `detached` sessions and Agent Harbor's session registry owns
  their teardown.
- **Streaming** (`record` progress, `wait` polls, `watch`) is consumed only over
  serve. On the CLI, `wait` and `record` block and return one envelope, and
  `watch` writes its events to the `--events-file` the binding names.
- **Cancellation** is a serve `cancel` request. On the CLI the binding sends
  `SIGTERM` to the child, and GuiAssert answers exit 8 / `signal` with a
  finalized partial recording.
- **Paths** (`--out`, `--state-dir`, `--image`) name paths on the host where
  GuiAssert runs. Both transports are local to that host in contract 1.

## Concurrency

GuiAssert serializes verbs that mutate one session (a per-session lock) and,
over serve, runs requests for one session in arrival order. The binding
additionally **serializes input verbs per session within an Agent Harbor
process**, shared by every clone of one binding, so concurrent Agent Harbor
callers queue in-process instead of interleaving keystrokes or failing on
GuiAssert's lock. Reads (`tree`, `windows`, `screenshot`, `ocr --image`) are not
serialized by the binding; `vision-*` verbs run concurrently up to the daemon's
`--max-concurrency`.

## Contract version

The binding requires contract **`guiassert-desktop` major 1**, and any minor.

**Window identity (M11, a contract minor).** The window listing carries `pid`
(the owning process) and `windowId` (a stable id), and `ah desktop focus-window
<WINDOW_ID>` raises a window by that id, routed through the daemon. Listings
written before the minor still parse (`pid` and `windowId` default to absent).
The daemon is to perform the raise with GuiAssert's `window-focus`; a GuiAssert
build that lacks `window-focus` answers `unsupported`, which the daemon reports
as a refused raise, not as a contract mismatch. That path is not built yet: the
macOS daemon answers `backend-unavailable` for `focus-window` until the
window-to-element mapping exists, and `windowId` is not yet filled. Upstream
GuiAssert must ship this minor in the pinned revision; this binding does not yet
check the minor.

- On the CLI it passes `--contract 1` on every invocation. A binary that does
  not implement major 1 answers exit 2 / `contract-unsupported`, which the
  binding reports as a contract mismatch naming the binary's path.
- Over serve it reads the `ready` line's `contract` and sends `hello` with
  `contract: [1]`; `accepted: false` (or a `ready` line whose major is not 1)
  stops the daemon, and the binding reports a contract mismatch without running
  any verb.
- `ah desktop doctor` runs `guiassert version` and reports the GuiAssert
  version, the contract `major.minor` and the compiled-in backends.
- On a mismatch nothing falls back to the native substrate: falling back would
  hide that the selected substrate is not the one running. The operator either
  installs a matching `guiassert` (the Nix-pinned one is always matching) or
  selects `native`.

A new contract major is adopted by changing this document, the binding and the
pinned GuiAssert revision together.

## Configuration and selection

| Setting                                      | Meaning                                                                                                                                                                   |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah desktop --substrate <native\|guiassert>` | selects the desktop substrate for this command (and for `ah desktop mcp-server`, every tool call it serves); default: `guiassert` on Linux, `native` on macOS and Windows |
| `AH_DESKTOP_SUBSTRATE`                       | the same selection for every `ah desktop` command and the MCP server; the flag wins                                                                                       |
| `AH_GUIASSERT_BIN`                           | the `guiassert` binary (default: `guiassert` on `PATH`, which the Nix-built `ah` wrapper provides)                                                                        |
| `AH_GUIASSERT_TRANSPORT`                     | `cli` or `serve` (default: `cli` for one-shot commands, `serve` for the MCP server, scripts and capture passes)                                                           |
| `AH_GUIASSERT_SOCKET`                        | serve transport: connect to an existing `guiassert serve --listen unix:<path>` instead of spawning a `--stdio` child                                                      |
| `AH_GUIASSERT_STATE_DIR`                     | forwarded as `--state-dir` (default: a directory under Agent Harbor's desktop session metadata directory, so GuiAssert's session records live beside Agent Harbor's)      |
| `AH_GUIASSERT_TIMEOUT_MS`                    | default `--timeout-ms` for verbs that have no Agent Harbor timeout of their own                                                                                           |

The selection is **orthogonal** to `AH_DESKTOP_SESSION_BACKEND`, which keeps
its meaning: `real` (an isolated Agent Harbor-managed session, the Linux
default) maps to a GuiAssert `headless` session; `macos-isolated` (the
long-lived session of the managed macOS executor image's own account) maps to
the `isolated` kind; `local` (the macOS default, opt-in on Linux) maps to
GuiAssert's `host` session;
`mock` keeps Agent Harbor's own fixture tree, which tests the command surface
without any substrate, when the native substrate is selected; an explicit
`guiassert` selection is checked first and is never answered from that fixture. Agent Harbor never sets `GUIASSERT_BACKEND`, so
GuiAssert's own platform defaults apply; the fixture backend is selected only
by the contract tests.

The default is **per platform** and flips only at that platform's switch-over
(below): `guiassert` on **Linux** (GA5a), `native` on macOS (until GS12) and
Windows (until GS14). `--substrate native` / `AH_DESKTOP_SUBSTRATE=native`
selects the native backends on every platform until their removal (GA6), and
`--substrate guiassert` selects GuiAssert where it is not the default.
`ah desktop doctor` reports which substrate answered (`substrate`). An
unknown `--substrate` value is a usage error. GuiAssert selected, by the
default or explicitly, with the binary missing or not executable is a
capability error (`missing-binary`) on both transports whose remedy names
every fix: the dev shell or the `ah` package (both ship `guiassert`),
`AH_GUIASSERT_BIN`, or `--substrate native`. It is never a fallback to
`native`.

## Packaging

GuiAssert is provided by Nix, as gosti's `vm-harness` is:

- a `guiassert` flake input in `flake.nix` (`github:metacraft-labs/GuiAssert/agents`,
  whose `flake.lock` entry pins the revision; following Agent Harbor's
  `nixpkgs`, with which both packages build), with a comment naming this
  specification and the lowest revision the binding supports (`85b2dc3`, the
  frozen contract 1.0 with the fixture's failure injection and the vision
  verbs; the X11 scroll test needs GuiAssert's `linux-xtest` backend, so it is
  pinned at `dfff95f` or later);
- the dev shell (`nix/devshell.nix`) puts both `guiassert` and
  `guiassert-fixture` on `PATH`;
- the `agent-harbor` package (`nix/packages.nix`) adds `guiassert` to its
  runtime dependencies (`guiassertHardDeps`, not Linux-gated), so the `ah`
  wrapper's `PATH` resolves the bare `guiassert` name to the pinned store
  path. `AH_GUIASSERT_BIN` still overrides it. On Linux this is what the
  default substrate runs, so an `ah` installed any other way must put
  `guiassert` on `PATH` (or set `AH_GUIASSERT_BIN`); otherwise the error
  above names the fix.

A GuiAssert bump is a `flake.lock` change; it lands only when
`just test-guiassert-binding` is green against the new revision.

## Correctness gate: contract tests against `guiassert-fixture`

`guiassert-fixture` is the real `guiassert` CLI and `serve` built with only
GuiAssert's deterministic **fixture backend** (GuiAssert spec §9.2), shipped as
a flake package beside `guiassert`. Its state persists across invocations
(typing into the fixture form's field changes the tree; clicking Submit adds a
status label that both `tree` and `ocr` see), and it injects failures on
request (`GUIASSERT_FIXTURE_FAIL`, `GUIASSERT_FIXTURE_DENY`,
`GUIASSERT_FIXTURE_UNAVAILABLE`, `GUIASSERT_FIXTURE_DELAY_MS`). It is not a mock
of GuiAssert: the only stand-in is GuiAssert's own sanctioned backend, below the
CLI, serve and wire contract that the binding is responsible for. No display,
no permission and no network are needed.

| Test                                                                              | What it proves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `e2e_ah_drives_guiassert_fixture_over_cli`                                        | Every verb Agent Harbor uses, through the binding, each a separate `guiassert-fixture` process: session start/list/stop, launch, windows, tree, find, element action, type, key, click, scroll, drag, screenshot, OCR round-trip, recording                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `e2e_ah_drives_guiassert_fixture_over_serve`                                      | The same scenario over `guiassert-fixture serve --stdio`, plus `hello`, cancellation of a delayed verb (exit 8), an owner-lifetime session stopped on shutdown, and per-session ordering of input                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `test_ah_maps_every_guiassert_exit_code`                                          | Exit codes 1–8 (each reason of the table), injected through the fixture and produced by it naturally, map to the error in the table above over both transports; the injected `message` is fixed text unrelated to every mapped error, so a binding that read it would fail                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `test_ah_rejects_unsupported_guiassert_contract_major`                            | A binary answering `contract-unsupported` (CLI) or `accepted: false` (serve) is reported as a contract mismatch and no verb runs                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `test_ah_never_puts_typed_text_in_guiassert_argv`                                 | On the CLI transport the spawned argv never contains the typed text; the envelope reports only its length                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `test_ah_maps_ocr_boxes_to_desktop_coordinates`                                   | An OCR word box from a fixture capture with a non-zero `origin` and `scale` ≠ 1 maps to the fixture element's desktop bounds                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `test_ah_vision_compare_via_guiassert_fixture`                                    | Over both transports and from a session-bound handle: identical fixture frames compare with SSIM 1.0 (every tile too), a frame after the Submit click compares lower with its label's tile lowest, differently sized frames are an invalid request and a missing image is not-found                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `test_ah_vision_segment_and_windows_via_guiassert_fixture`                        | Over both transports: a two-state PNG frame sequence is two segments at the threshold Agent Harbor passes (one at a threshold above the change), and a two-window fixture frame yields the two window rectangles, with their titles under `--ocr`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `test_ah_scroll_keeps_pixels_where_the_backend_takes_them`                        | On a backend that takes pixel scrolls the amount is sent as `--unit pixel`, unchanged, and the session's input backend is read once                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `test_ah_scrolls_x11_sessions_in_wheel_notches` (Linux)                           | On a private Xvfb with the real `guiassert` (`linux-xtest`), a pixel scroll is sent as notches and succeeds over both transports, while the same scroll in pixels is GuiAssert's exit 4                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `test_ah_screen_activity_*` (`ah-screen-activity`)                                | Change detection (first, unchanged, label added, resized, unreadable frame), recording segmentation under the same threshold, and pixel window detection mapped to desktop coordinates through a capture's origin                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `test_ah_session_options_and_paced_drag_via_guiassert_fixture`                    | Over both transports: `session-start` with the Agent Harbor id as `--name`, a size and `--scale` (read back in the session's display), `name-in-use` on a second start, `--vnc` reaching GuiAssert (the fixture's missing `session-vnc`), and `drag --path --duration-ms`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `e2e_ah_desktop_*_via_guiassert` (`ah-cli`, `tests/desktop_guiassert_routing.rs`) | The built `ah` against the fixture, every effect read back by a separate `guiassert-fixture` process: the session lifecycle (new, list, info, friendly-name targeting, kill, the idle reaper, a used name and `mock` refused), recordings by id (and scoped to their session: with one in each of two sessions, `record-stop --session` takes its own, and another session's is refused), `capture-pass`, `run-script` and human cadence (per-character `type` requests at Agent Harbor's pace, never in argv, corrected typos, `move` approach before `click`, one paced `drag --path`); the orphan of a `SIGKILL`ed host stopped by the next `session list`; `--new` refused; agent-owned sessions (`agent start --with-desktop`: an owner-lifetime session with the agent's environment, stopped when the agent exits, is `SIGKILL`ed, or dies with its daemon) and the native opt-out |
| `e2e_linux_desktop_substrate_default_is_guiassert` (`ah-cli`)                     | With no selection the platform default runs (GuiAssert on Linux, its tree and the spy seeing `guiassert` run; native elsewhere, no `guiassert` process), `AH_DESKTOP_SUBSTRATE=native` and `--substrate native` select native over it (and the flag wins over the variable) and `doctor` reports the substrate; an unknown value is a usage error; `guiassert` with the binary missing is a capability error, not a native fallback; a verb not routed yet is refused; with `guiassert` selected the verb really reaches it                                                                                                                                                                                                                                                                                                                                                               |

`just test-guiassert-binding` runs these with `AH_REQUIRE_GUIASSERT_FIXTURE=1`,
which turns a missing `guiassert-fixture` into a **failure** instead of a
recorded skip, on the required Linux and macOS CI legs. Without the variable, a
developer host lacking the fixture records the skip through `ci-skip-tracker`.
The test file headers justify the fixture as the one sanctioned stand-in, per
the workspace mocking policy, and the three `#!/bin/sh` shims some cases put in
front of the real binary: an argv recorder (the CLI argv is observable on every
Unix; Linux also reads the live process's `/proc/<pid>/cmdline`), and two
rewriters that turn the binding's `--contract 1` and `hello` `contract: [1]`
into major 2 so the real fixture gives its genuine `contract-unsupported` and
`accepted: false` answers. The one test that needs a display,
`test_ah_scrolls_x11_sessions_in_wheel_notches`, has no stand-in at all: it
starts its own private `Xvfb` and drives the real `guiassert` on it (on Linux
the variable also makes a missing `guiassert` or `Xvfb` a failure). The recipe
runs through `scripts/run-test-suite.sh` like every nextest run, without the ephemeral Postgres `test-gosti-binding`
uses: nothing here opens a database, mounts AgentHarborFS or takes a snapshot.

## Switch-over and the parity gate

The default flips **per platform**, only when that platform's parity evidence
is green in GuiAssert's ledger and Agent Harbor's own computer-use suite passes
with the GuiAssert substrate selected:

| Platform | GuiAssert parity milestone | Agent Harbor gate (on the GuiAssert substrate)                                                                                                                                                                                                                        |
| -------- | -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | GS12                       | the macOS computer-use e2e suite, including the isolated executor session cases                                                                                                                                                                                       |
| Linux    | GS13                       | the Linux computer-use e2e suite (`tests/computer-use/e2e_linux_*`) on the default substrate, in linux-sway and linux-xvfb GuiAssert sessions: `just computer-use-guiassert-linux` (GuiAssert GS15 `e2e_ah_computer_use_suite_on_guiassert_backend`); flipped in GA5a |
| Windows  | GS14                       | the Windows computer-use suite; until GS14 Windows keeps the native Rust path                                                                                                                                                                                         |

Flipping a platform changes the default of `AH_DESKTOP_SUBSTRATE` on that
platform only; `--substrate native` stays available there until the removal.

The Linux suite asserts Agent Harbor's documented contract on whichever
substrate is selected (`tests/computer-use/support/linux_desktop_lib.sh`):
the substrate is read from `ah desktop doctor`, and an assertion on a detail
only the native implementation produces (the `desktop frame` tree root,
`launch_method`, the `wlrctl` provider and injection point, the bundled sway
config, the WebDriver endpoint, the fixed 1920x1080 layout, Appium as a
precondition) runs only when the native substrate is selected. On the
GuiAssert substrate each script starts its own private GuiAssert session with
Agent Harbor's GTK fixture, a step the native script would skip is a failure,
and the session's teardown is checked through GuiAssert itself. Out of the
suite's scope, with their native substrate selected explicitly where they
drive a routed verb: remote view and RustDesk (Agent Harbor surfaces, not
delegated), Orca and speech-dispatcher speech capture (not in this
initiative), the Appium backend's own test (GuiAssert reads AT-SPI without
Appium), and the agent-owned browser profile (no desktop verb). The MCP
roundtrip and `run-script` are in scope since GA5a routed them.
`get-text --fallback --trace` exists on neither substrate, so its script
skips on both.
Scenarios whose subject is Agent Harbor policy or surfaces (remote view,
speech, MCP) run unchanged on both substrates, because they call the same
mapped verbs.

## Retiring the native backends

The native capture, OCR, tree, input and off-screen session code under
`crates/ah-cli/src/use_cmd/desktop/` (the Appium/AT-SPI tree readers, the
`wlrctl`/`wtype` and `CGEvent` input paths, `grim`/`wf-recorder`/`screencapture`
capture, Tesseract invocation, the nested-sway and macOS isolated session
bootstraps) is duplicated mechanism. It is removed only when **all** of these
hold (GuiAssert GS16):

1. the default has flipped on macOS, Linux and Windows (GS12, GS13, GS14 and
   GS15 completed);
2. Agent Harbor's computer-use suite is green on every platform with the native
   backends deleted;
3. every contract change request recorded in GuiAssert's ledger for Agent
   Harbor is either implemented or explicitly withdrawn.

Agent Harbor's policy layers (the table above) are untouched by the removal,
and `ah-vm-computer-use` (visual-only driving of a guest VM over its
hypervisor's VNC, [VM-Powered-Computer-Use.md](VM-Powered-Computer-Use.md)) is
out of scope: a guest VM is not a GuiAssert session.

## Related Specifications

- [Computer-Use.md](Computer-Use.md) — the desktop automation domain spec this substrate serves
- [CLI/desktop.md](../CLI/desktop.md) — `ah desktop` command reference
- [VM-Orchestration-Overview.md § The gosti substrate](../VM-Orchestration/VM-Orchestration-Overview.md#the-gosti-substrate-gostiorchestrator) — the same consumption pattern for VM backends
- [Screen-Activity-Archive.md](../Screen-Activity-Archive.md) — the consumer of the vision verbs
- [VM-Powered-Computer-Use.md](VM-Powered-Computer-Use.md) — the visual-only VM flavour, not served by GuiAssert
