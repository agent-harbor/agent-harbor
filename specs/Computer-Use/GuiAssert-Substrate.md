<!-- cspell:words guiassert GUIASSERT NDJSON AXDocument wlrctl wtype -->

# Computer Use — the GuiAssert Desktop Substrate

> **Status:** 🚧 In Progress — this consumer specification is written; the
> binding crate, its contract tests and the Nix packaging are ☐ Planned and wait
> for GuiAssert's `guiassert-fixture` binary (GuiAssert milestone GS2). The
> native desktop backends remain the default on every platform.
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

| Component                                                                  | Status | Notes                                                                  |
| -------------------------------------------------------------------------- | ------ | ---------------------------------------------------------------------- |
| This consumer specification                                                | 🚧     | Written; contract change requests recorded in GuiAssert's ledger (GS0) |
| `ah-desktop-guiassert` binding crate (CLI and serve transports)            | ☐      | Waits for GuiAssert GS2 (`guiassert`, `guiassert serve`, fixture)      |
| Contract tests against `guiassert-fixture` (`just test-guiassert-binding`) | ☐      | Waits for GuiAssert GS2                                                |
| Nix flake input and dev-shell `PATH`                                       | ☐      | Waits for GuiAssert's flake `packages` outputs (GS2)                   |
| Vision verbs (`vision-compare`, `vision-segment`, `vision-windows`)        | ☐      | Waits for GuiAssert GS4                                                |
| Default flip, per platform                                                 | ☐      | macOS after GS12, Linux after GS13, Windows after GS14 (GS15)          |
| Removal of the duplicated native Rust backends                             | ☐      | Only after parity on every platform (GS16)                             |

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
  the characters. The binding sends typed text over serve's stdin pipe or, on
  the CLI transport, never in `argv` (see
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
  [Contract version](#contract-version)) before the first `run`.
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

| Agent Harbor operation (CLI / MCP)                                        | GuiAssert verb and flags                                                                                | Notes                                                                                                                                                                                       |
| ------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `doctor` / capability checks                                              | `version`, `capabilities --probe`, `permissions`                                                        | Agent Harbor's `doctor --json` features are derived from `capabilities.features`; `--request-permissions` → `permissions --request accessibility`                                           |
| `session new` / `with_desktop_new` (☐ MCP tool)                           | `session-start --kind <kind> [--name <n>] [--width W --height H] [--vnc] [--lifetime detached\|owner]`  | `--kind` follows `AH_DESKTOP_SESSION_BACKEND`: `real` (the Linux default) → `headless`, `macos-isolated` → `isolated`, `local` (the macOS default) → the reserved `host` session (no start) |
| `session list` / `with_desktop_list` (☐ MCP tool)                         | `session-list`                                                                                          | Agent Harbor joins each `Session` with its own registry record (owner, task, remote view)                                                                                                   |
| `session kill` / `with_desktop_kill` (☐ MCP tool)                         | `session-stop <id>`                                                                                     | `host` is never stopped                                                                                                                                                                     |
| session status / reconciliation                                           | `session-info <id>`                                                                                     | `state: "error"` with `stateReason` → the session is reported dead, never running                                                                                                           |
| `launch` / `desktop_launch`                                               | `app-launch --session <id> [--wait-window-ms N] -- <argv…>`                                             | Agent Harbor still decides the argv and environment additions (for example the Chromium accessibility switches)                                                                             |
| `list-apps` / `desktop_list_apps`                                         | `apps`                                                                                                  |                                                                                                                                                                                             |
| `windows` / `desktop_windows` (`--app`, `--focused`, `--workspace`)       | `windows [--app <name>]`                                                                                | `--focused` (`Window.focused`) and `--workspace` (`Window.document`, C4, or the title) are filters Agent Harbor applies                                                                     |
| `focus <window>` (window)                                                 | `window-focus <window-id>`                                                                              |                                                                                                                                                                                             |
| `tree` / `desktop_get_tree` (`--app`, `--max-depth`)                      | `tree (--app <name> \| --pid N \| --focused) --depth N`                                                 | No `--app` → `--focused`                                                                                                                                                                    |
| `find` / `desktop_find_elements` (`--role`, `--name`, `--state`, `--app`) | `find [--app] [--role r] [--name-contains s --ignore-case] [--state s]…`                                | Agent Harbor's `--name` is a case-insensitive substring match (C13)                                                                                                                         |
| `element <path>` / `desktop_get_element`                                  | `element <path>`                                                                                        |                                                                                                                                                                                             |
| `text <path>` / `desktop_get_text`                                        | `element <path>`                                                                                        | the first non-empty of `Node.text` (C2), `value`, `name`                                                                                                                                    |
| `wait <condition>` / `desktop_wait`                                       | `wait --element <filter> --wait-ms N`                                                                   | `--timeout` seconds → `--wait-ms`                                                                                                                                                           |
| `action <path> <name>` / `desktop_do_action`                              | `element-action <path> <action> [--value v]`                                                            | `click`/`activate` → `press`; `set_value` → `set-value`; `clear` → `set-value --value ""`; `select`, `expand`, `scroll` → `select`, `expand`, `scroll-to-visible`                           |
| `focus <path>` / `desktop_focus`                                          | `element-action <path> focus`                                                                           |                                                                                                                                                                                             |
| `type <text>` / `desktop_type`                                            | `type` (text in the serve request, or `type --stdin` on the CLI, C14)                                   | Cadence presets: see [Inputs that differ between transports](#inputs-that-differ-between-transports)                                                                                        |
| `key <combo>` / `desktop_key`                                             | `key <combo>`                                                                                           | Agent Harbor's key names and modifier aliases are translated to GuiAssert's key table                                                                                                       |
| `click <x> <y>` / `desktop_click` (`--button`, `--modifiers`)             | `click --at x,y [--button b] [--count N] [--modifiers m,…]`                                             | `--button double` → `--button left --count 2`                                                                                                                                               |
| `desktop_mouse_move` (☐ MCP tool)                                         | `move --to x,y`                                                                                         |                                                                                                                                                                                             |
| `scroll` / `desktop_scroll` (`--x`, `--y`, `--direction`, `--amount`)     | `scroll --at x,y --dx N --dy N --unit pixel`                                                            | `up`/`left` negate the amount on the matching axis                                                                                                                                          |
| `drag` / `desktop_drag` (`--from`, `--to`)                                | `drag --from x,y --to x,y`                                                                              |                                                                                                                                                                                             |
| `screenshot` / `desktop_screenshot` (`--region`, `--app`, `-o`)           | `screenshot --out <path> [--region x,y,w,h \| --window <id>]`                                           | `x1,y1,x2,y2` → `x,y,w,h`; `--app` resolves to a window through `windows`                                                                                                                   |
| `record --duration` / `desktop_record`                                    | `record --out <path> --duration-ms N`                                                                   |                                                                                                                                                                                             |
| `record-start` / `record-stop`                                            | `record-start --out <path>`, `record-stop <recording-id>`                                               | Recording ids replace today's single host-global recording                                                                                                                                  |
| `ocr` / `desktop_ocr` (`--region`, `--app`)                               | `ocr (--region x,y,w,h \| --window <id> \| --display <id>) --out <path> --lang eng`                     | Tesseract `eng` stays the version-1 language ([Computer-Use.md § OCR Engine](Computer-Use.md#ocr-engine))                                                                                   |
| `capture-pass`                                                            | `windows` (probe), `key` / `type` / `click` / `element-action` (steps), `screenshot --window` (capture) | The plan, settling rule, frame validation and manifest stay in Agent Harbor                                                                                                                 |
| tree-then-OCR fallback (`VisualFallback`)                                 | `element` / `tree`, then `ocr`                                                                          | GuiAssert supplies both stages; the fallback decision stays in Agent Harbor                                                                                                                 |
| screen-activity change detection and pixel window detection               | `vision-compare`, `vision-segment`, `vision-windows`                                                    | ☐ after GuiAssert GS4 ([Screen-Activity-Archive.md](../Screen-Activity-Archive.md))                                                                                                         |

### Sessions

Agent Harbor's session model ([Computer-Use.md § Desktop Session Object](Computer-Use.md#desktop-session-object))
stays Agent Harbor's. With the GuiAssert substrate selected:

- `ah desktop session new` still allocates the Agent Harbor `sessionId`, the
  registry entry and the `DesktopSession` metadata, and still runs Agent
  Harbor's lifecycle host process, which now owns only policy: the idle
  reaper (`--idle-timeout`), owner tracking for implicit resolution and
  `attach`, and teardown of the remote view. It starts the desktop with
  `session-start --kind <kind> --lifetime detached --name <sessionId>` (the kind
  mapped in the table above) and
  records GuiAssert's `Session.id` in the metadata; teardown is
  `session-stop`. The nested sway, private D-Bus and AT-SPI bootstrap
  (`LinuxSubstrate`) and the WebDriver service are GuiAssert's session host's
  job and are not started by Agent Harbor.
- `displayHandle` and `accessibilityHandle` are filled from `Session.env`
  (`WAYLAND_DISPLAY` / `DISPLAY`, the session bus and AT-SPI bus addresses);
  `state: degraded` is Agent Harbor's reading of a `running` session whose
  `capabilities --session` reports a needed feature as `degraded` or
  `unavailable`.
- Sessions owned by an agent process (`ah agent start --with-desktop`) use the
  serve transport with `--lifetime owner`: the daemon is a `--stdio` child of
  that process, so the session ends when the process does. The agent receives
  `Session.env` (minus `Session.envUnset`, change request C6) as today it
  receives the substrate's environment.
- Remote view stays Agent Harbor's: its wayvnc and RustDesk providers attach
  to the display named by `Session.env`, exactly as they attach to the native
  session's display today. GuiAssert's optional loopback `Session.vnc` endpoint
  may back the wayvnc provider later; it is not required.
- The headless display that `crates/ah-cli/src/display_session.rs` provides for
  Electron browser automation is not an `ah desktop` session and is out of
  scope here; it can move onto `session-start --kind headless` once Linux
  parity holds.

Not delegated, and therefore unmapped: remote view (`session remote-view …`,
wayvnc/noVNC/RustDesk providers; the session only reports its loopback VNC
endpoint, `Session.vnc`), `login-session` and browser profiles, screen-reader
speech capture (`sr-*`), `run-script` (it calls the verbs above), and the
`internal-session-host` / `webdriver-run` helpers, which GuiAssert's own session
host replaces when the substrate is selected.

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
Outstanding Tasks. The binding relies on them as follows; until each is folded
into the contract, the mapping row that needs it is incomplete, and the GS15
switch-over for a platform waits for every request it relies on.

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

| Exit / transport outcome                                                                    | Agent Harbor `DesktopError`                                                                                                                                        |
| ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 0 with an `ok: true` envelope                                                               | success                                                                                                                                                            |
| 1 `internal`                                                                                | internal error (a GuiAssert defect; reported with the envelope)                                                                                                    |
| 2 `bad-args`                                                                                | invalid request; with reason `contract-unsupported`, a contract mismatch (see [Contract version](#contract-version))                                               |
| 3 `not-found`                                                                               | not found, by `reason`: `session` → the desktop session is gone; `element` → no element at that path; `window` / `app` / `display` / `recording` / `file` likewise |
| 4 `backend-unavailable`                                                                     | capability unavailable, naming the feature (Computer-Use.md requires the missing capability in the payload); reason `session-not-running` → the session is dead    |
| 5 `backend-error`                                                                           | operation failed; reason `stale-path` → the element changed since it was read (re-read the tree); `busy` → retried once after a short delay, then operation failed |
| 6 `permission-denied`                                                                       | permission missing (`remedy` names the permission, the identity that needs it and the settings path)                                                               |
| 7 `timeout`                                                                                 | timed out: `condition-not-met` → the wait condition never held; `deadline` → the verb ran out of time                                                              |
| 8 `cancelled`                                                                               | cancelled (by Agent Harbor's own cancel, a signal or a daemon shutdown)                                                                                            |
| cli: the `guiassert` binary is missing or not executable                                    | capability unavailable, naming `guiassert`                                                                                                                         |
| cli: killed by a signal, no envelope, or an envelope that is not one line of JSON           | internal error                                                                                                                                                     |
| serve: the daemon cannot be started, or the socket is unreachable                           | capability unavailable, naming `guiassert serve` — nothing ran                                                                                                     |
| serve: `protocol-error`, the daemon exits, or the stream ends before the request's `result` | **state unknown**: the verb may or may not have run                                                                                                                |
| any code outside 0–8                                                                        | internal error                                                                                                                                                     |

**State unknown is deliberate.** Once a request has reached the daemon, a
broken stream does not tell the caller whether the verb ran. An input verb is
never retried on it (a click must not be delivered twice); a session verb is
reconciled with `session-info` / `session-list` before anything destructive is
done.

`busy` is the only outcome the binding retries on its own, because it means
GuiAssert refused to start the verb (its per-session lock was held), not that
the verb partly ran.

## Inputs that differ between transports

- **Typed text.** Over serve, the text travels in the request's `argv` on the
  daemon's stdin pipe, which no other process can read. Over the CLI it must not
  appear in `argv` (visible to other local users through the process table):
  the binding pipes it to `type --stdin` (and a secret `set-value` to
  `element-action --value-stdin`), change request C14. Until GuiAssert has those
  flags, it writes the text to a 0600 file in a 0700 directory that it deletes
  after the verb (`type --text-file`), and a secret `set-value` is supported only
  over serve. The binding never falls back to `argv`.
- **Human cadence** ([Computer-Use.md § Tier 2.5](Computer-Use.md#tier-25-human-cadence-options)).
  Agent Harbor generates the timing and the motion path (the shared
  `ah-automation-pacing` presets); GuiAssert delivers them. Cadenced typing
  (per-character `type` and `key BackSpace` for typo-and-correct) and curved
  pointer motion (a series of `move` before `click`) are composed from per-step
  requests, and a curved drag is one `drag --path` (change request C17). They
  are therefore supported only over serve, where ordering per session is
  guaranteed and a request costs no process start. On the CLI transport a cadence or motion
  option is refused (`strict`) or ignored with a warning (`best_effort`), as the
  cadence `backend` field already defines.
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

| Setting                                      | Meaning                                                                                                                                                              |
| -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah desktop --substrate <native\|guiassert>` | selects the desktop substrate for this command (and for `ah desktop mcp-server`, every tool call it serves)                                                          |
| `AH_DESKTOP_SUBSTRATE`                       | the same selection for every `ah desktop` command and the MCP server; the flag wins                                                                                  |
| `AH_GUIASSERT_BIN`                           | the `guiassert` binary (default: `guiassert` on `PATH`, which the Nix-built `ah` wrapper provides)                                                                   |
| `AH_GUIASSERT_TRANSPORT`                     | `cli` or `serve` (default: `cli` for one-shot commands, `serve` for the MCP server, scripts and capture passes)                                                      |
| `AH_GUIASSERT_SOCKET`                        | serve transport: connect to an existing `guiassert serve --listen unix:<path>` instead of spawning a `--stdio` child                                                 |
| `AH_GUIASSERT_STATE_DIR`                     | forwarded as `--state-dir` (default: a directory under Agent Harbor's desktop session metadata directory, so GuiAssert's session records live beside Agent Harbor's) |
| `AH_GUIASSERT_TIMEOUT_MS`                    | default `--timeout-ms` for verbs that have no Agent Harbor timeout of their own                                                                                      |

The selection is **orthogonal** to `AH_DESKTOP_SESSION_BACKEND`, which keeps
its meaning: `real` (an isolated Agent Harbor-managed session, the Linux
default) maps to a GuiAssert `headless` session; `macos-isolated` (the
long-lived session of the managed macOS executor image's own account) maps to
the `isolated` kind; `local` (the macOS default, opt-in on Linux) maps to
GuiAssert's `host` session;
`mock` keeps Agent Harbor's own fixture tree, which tests the command surface
without any substrate. Agent Harbor never sets `GUIASSERT_BACKEND`, so
GuiAssert's own platform defaults apply; the fixture backend is selected only
by the contract tests.

GuiAssert is **opt-in**: `native` is the default on every platform until that
platform's switch-over (below). An unknown `--substrate` value is a usage
error. Selecting `guiassert` when the binary is missing is a capability error,
not a fallback to `native`.

## Packaging

GuiAssert is provided by Nix, as gosti's `vm-harness` is:

- a `guiassert` flake input in `flake.nix` pinning a GuiAssert revision
  (`github:metacraft-labs/GuiAssert/<rev>`, following Agent Harbor's
  `nixpkgs`), with a comment naming this specification and the lowest
  revision the binding supports;
- the dev shell (`nix/devshell.nix`) puts both `guiassert` and
  `guiassert-fixture` on `PATH`;
- the `agent-harbor` package (`nix/packages.nix`) adds `guiassert` to its
  runtime dependencies, so the `ah` wrapper's `PATH` resolves the bare
  `guiassert` name to the pinned store path. `AH_GUIASSERT_BIN` still
  overrides it.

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

| Test                                                   | What it proves                                                                                                                                                                                                                              |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `e2e_ah_drives_guiassert_fixture_over_cli`             | Every verb Agent Harbor uses, through the binding, each a separate `guiassert-fixture` process: session start/list/stop, launch, windows, tree, find, element action, type, key, click, scroll, drag, screenshot, OCR round-trip, recording |
| `e2e_ah_drives_guiassert_fixture_over_serve`           | The same scenario over `guiassert-fixture serve --stdio`, plus `hello`, cancellation of a delayed verb (exit 8), an owner-lifetime session stopped on shutdown, and per-session ordering of input                                           |
| `test_ah_maps_every_guiassert_exit_code`               | Exit codes 1–8, injected through the fixture, each map to the error in the table above, with the fixture's `message` replaced by unrelated text to prove the binding never reads it                                                         |
| `test_ah_rejects_unsupported_guiassert_contract_major` | A binary answering `contract-unsupported` (CLI) or `accepted: false` (serve) is reported as a contract mismatch and no verb runs                                                                                                            |
| `test_ah_never_puts_typed_text_in_guiassert_argv`      | On the CLI transport the spawned argv never contains the typed text; the envelope reports only its length                                                                                                                                   |
| `test_ah_maps_ocr_boxes_to_desktop_coordinates`        | An OCR word box from a fixture capture with a non-zero `origin` and `scale` ≠ 1 maps to the fixture element's desktop bounds                                                                                                                |

`just test-guiassert-binding` runs these with `AH_REQUIRE_GUIASSERT_FIXTURE=1`,
which turns a missing `guiassert-fixture` into a **failure** instead of a
recorded skip, on the required Linux and macOS CI legs. Without the variable, a
developer host lacking the fixture records the skip through `ci-skip-tracker`.
The test file header justifies the fixture as the one sanctioned stand-in, per
the workspace mocking policy.

## Switch-over and the parity gate

The default flips **per platform**, only when that platform's parity evidence
is green in GuiAssert's ledger and Agent Harbor's own computer-use suite passes
with the GuiAssert substrate selected:

| Platform | GuiAssert parity milestone | Agent Harbor gate (on the GuiAssert substrate)                                  |
| -------- | -------------------------- | ------------------------------------------------------------------------------- |
| macOS    | GS12                       | the macOS computer-use e2e suite, including the isolated executor session cases |
| Linux    | GS13                       | the Linux computer-use e2e suite (`tests/computer-use/e2e_linux_*`)             |
| Windows  | GS14                       | the Windows computer-use suite; until GS14 Windows keeps the native Rust path   |

Flipping a platform changes the default of `AH_DESKTOP_SUBSTRATE` on that
platform only; `--substrate native` stays available there until the removal.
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
