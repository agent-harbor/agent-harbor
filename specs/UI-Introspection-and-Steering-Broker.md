---
title: UI Introspection and Steering Broker
status: draft
last_updated: 2026-11-27
---

# UI Introspection and Steering Broker

<!-- cspell:words webview webviews neovim emacs ratatui unentitled FQDN codelens sparklines -->

## 1. Overview & First-Principles Motivation

In Agent Harbor, coding agents frequently run in long-horizon, autonomous, or parallel configurations. Furthermore, agent sessions often execute on **remote executors** (dedicated build servers, Linux virtual machines, cloud worker instances) while the developer supervises work from a local workstation running an IDE (VS Code, Cursor, Neovim, Emacs), the WebUI in a browser, or a terminal TUI.

Agent Harbor's existing presence tracking ([`specs/Notification-Routing.md`](Notification-Routing.md)) records coarse presence channels (e.g. Slack, WebUI, Terminal) to route notifications to the active surface. However, supervising agents (such as Manager agents, coordinator sessions, or interactive pairing assistants) lack **deep real-time insight** into the user's immediate attention and focus:

- Which file, buffer, or document is the user currently reading or editing?
- What line number and column is their cursor on? What viewport range is displayed?
- What task, session, or branch is currently open in their editor or WebUI?
- Is the user actively typing, reviewing code, or currently idle?

Moreover, when an agent completes work, diagnoses a bug, prepares a diff, or needs clarification, it needs to guide the user's attention. However, from **first principles**, how an agent guides human attention must strictly balance agent utility against developer ergonomics and cognitive flow.

### Authoritative requirement: suggested UI actions (FES-AREQ6)

☐ Proposed, stated by the developer on 2026-11-04. An agent can suggest that
the user take certain actions in the front-end they are using ("open recording
in new tab", "show panel X"), and the user approves them with a single click;
a user may configure their workspace to auto-approve them. Why: agents produce
resources (recordings, diffs, results) that are best looked at in the
front-end, and the user stays in control of their screen. Observed: an agent's
suggestion appears as one approval card listing the actions; one click performs
them all; with auto-approval configured for those actions, they are performed
without the card. The card itself never takes focus.

### The First-Principles Design Decisions

1. **Focus Manipulation is Disallowed**:
   - Forcibly stealing active keyboard focus, switching active editor tabs while the user is typing, or hijacking the window creates severe friction and causes keystroke errors (the classic "Clippy" anti-pattern).
   - Therefore, **active focus manipulation (`focus_task`, stealing keyboard focus, switching active editor tabs) is strictly prohibited**.
2. **Freedom to Display Files and Diffs**:
   - What agents produce most frequently are **code changes and diagnostics**.
   - The broker grants agents the freedom to **reveal files** (in preview tabs or side-by-side splits without stealing active focus) and open first-class **side-by-side or inline diff comparisons** (`open_diff`).
3. **Range Highlighting Anchored to Async Feedback Threads**:
   - Rather than painting inert colored backgrounds, line range highlights are unified with the **Agent Feedback Subsystem** ([`specs/Agent-Feedback.md`](Agent-Feedback.md) & [`specs/Agent-Question-Automation.md`](Agent-Question-Automation.md)).
   - When an agent highlights a range or asks a question about code, it supplies target file/diff coordinates (`file_path`, `diff_id`, `start_line`, `end_line`).
   - The editor / WebUI renders this as an **inline comment thread** in the file/diff viewer.
   - The user can reply directly in the thread; the response is dispatched back to the agent with exact coordinates and citing the original `question_id`.
   - The broker provides an API for the agent to retrieve complete details for any question by ID (`GET /api/v1/sessions/{id}/questions/{question_id}`), ensuring full recovery if context dropped out of the LLM window.
4. **Pluggable Top-Bar Status & Deterministic Session Summaries**:
   - The top bar displays a sophisticated progress indicator (e.g. milestone progress with an interactive per-milestone popup menu).
   - Tasks running in `--loop=program` mode can override this surface with a pluggable, custom per-task status indicator.
   - Next to the indicator, a concise one-sentence session summary is displayed.
   - **Summary Precedence**: Milestone `:executive_summary:` trumps upstream agent recaps (intercepted from Claude Code / Codex streams by `llm-api-proxy`), which trump default task descriptions.
   - Because top-bar status and summaries are structurally and deterministically derived, **agents are not granted the ability to arbitrarily modify the status line**.
5. **Transparent Cross-Machine Brokering**:
   - Relays presence telemetry and UI viewing commands securely when the agent session runs on a remote executor while the UI runs on the developer's laptop.
6. **Defense-in-Depth Governance**:
   - Governed by the same permission model as the Sudo Broker and dynamic filesystem access (`disabled`, `read-only`, `dynamic`, `pre-granted`).

Implementation progress is tracked in [`milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org`](../milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org).

---

## 2. Architecture & Remote Brokering

### High-Level Topology

```
┌────────────────────────────────────────────────────────────────────────┐
│                        User Workstation / Local Machine                │
│                                                                        │
│   ┌─────────────────────┐   ┌─────────────────┐   ┌────────────────┐   │
│   │ VS Code / Cursor    │   │  Neovim / Emacs │   │  WebUI Browser │   │
│   │ (Extension Client)  │   │  (Plugin Client)│   │  (SolidJS app) │   │
│   └──────────┬──────────┘   └────────┬────────┘   └────────┬───────┘   │
│              │                       │                     │           │
│              │ (SSE / WebSocket: telemetry & viewing bus)  │           │
└──────────────┼───────────────────────┼─────────────────────┼───────────┘
               ▼                       ▼                     ▼
┌────────────────────────────────────────────────────────────────────────┐
│                      Agent Harbor Server / Daemon                      │
│                                                                        │
│   ┌────────────────────────────────────────────────────────────────┐   │
│   │                      UI Introspection Broker                   │   │
│   │  - Aggregates client heartbeats into UserPresenceState         │   │
│   │  - Applies privacy sanitization (path masking, title scrub)    │   │
│   └────────────────────────────────┬───────────────────────────────┘   │
│                                    │                                   │
│   ┌────────────────────────────────┴───────────────────────────────┐   │
│   │                UI Viewing & Comment Thread Broker              │   │
│   │  - Routes reveal_file and open_diff commands                   │   │
│   │  - Bridges code-anchored questions into Feedback Subsystem     │   │
│   │  - Manages top-bar status indicator & executive summary        │   │
│   └────────────────────────────────┬───────────────────────────────┘   │
└────────────────────────────────────┼───────────────────────────────────┘
                                     │ (REST API / Broker Socket)
                                     ▼
┌────────────────────────────────────────────────────────────────────────┐
│                       Remote Executor / Local Sandbox                  │
│                                                                        │
│   ┌────────────────────────────────────────────────────────────────┐   │
│   │                  Agent Session (Manager / Worker)              │   │
│   │                                                                │   │
│   │   ah agent ui presence      → Queries where user is            │   │
│   │   ah agent ui reveal        → Opens file in preview/beside     │   │
│   │   ah agent ui diff          → Opens side-by-side diff view     │   │
│   │   ah agent ui comment       → Posts anchored question thread   │   │
│   │   ah agent question get     → Retrieves question details by ID │   │
│   └────────────────────────────────────────────────────────────────┘   │
└────────────────────────────────────────────────────────────────────────┘
```

---

### Client Attention Reports

Every Agent Harbor client tells the broker, while it runs, whether the user is
at it. These reports are the broker's presence input: `UserPresenceState`
aggregates them, and Notification Routing's `PresenceTracker` reads their
attention fields to reach the user where they are
([Notification-Routing.md](Notification-Routing.md) § Whereabouts). The
richer fields (focused document, cursor, viewport) come later from the same
clients, under the privacy rules of this spec.

```
PUT    /api/v1/ui/clients/{client_id}       (authenticated as the user)
{
  "device_id":    "<uuid>",          // one per install, random
  "device_label": "<label>",         // shown in the user's device list, e.g. "Pixel 8 (PWA)"
  "surface":      "webui | gui | tui | pwa | native | background",
  "os_session_id": null,             // ah-background's OS login session, when linked
  "front_end_id": "ah-webui",        // a front-end descriptor id
  "visible":      true,
  "focused":      true,
  "last_input_at": "<RFC 3339>",    // null where the client cannot tell
  "locked":       false,             // null where the client cannot tell
  "camera_presence": null,           // { "mode": "face" | "operator", "seen_at": "<RFC 3339>" } when turned on
  "push_subscription_id": null       // the PWA's push subscription, if any
}
-> 200 { "lease_secs": 60, "report_every_secs": 20 }

DELETE /api/v1/ui/clients/{client_id}       (on unload; best effort)
```

- **Identity.** `client_id` names one running client: a tab, a window, a TUI
  process. `device_id` is a random identifier per install (a browser profile,
  a PWA install, the desktop app's data directory, a TUI's state directory),
  never derived from hardware identifiers or account names.
- **`front_end_id`** is a front-end descriptor id as the Front-End Surfaces
  plan's FES-M0 defines it: `ah-webui` (the WebUI and the PWA), `ah-tui`,
  `ah-gui`, or an extension's front-end id from its `extension.toml`. It is
  never a client instance, and it is not FES-AREQ10's `originFrontEnd`
  vocabulary (origin kinds; FES publishes the mapping between the two).
- **Timing.** A report holds for `lease_secs`. The client re-reports every
  `report_every_secs` and at once when `visible`, `focused` or `locked`
  changes. `last_input_at` advances at most once per 5 s, so input is not a
  request per keystroke.
- **What each client reports.** The WebUI and the PWA: page visibility,
  window focus, last keyboard or pointer input. The desktop app: the same,
  plus the OS lock state and idle time from Electron's `powerMonitor`
  ([Electron powerMonitor](https://www.electronjs.org/docs/latest/api/power-monitor)),
  with these limits:
  - `locked` comes from the `lock-screen` and `unlock-screen` events, which
    Electron emits on macOS and Windows only. On Linux the app reports
    `locked: null` (unknown) and the tracker relies on idle time.
  - The OS idle time (`getSystemIdleTime()`) caps `last_input_at`. On Linux
    an idle time stuck at 0 (common under Wayland) means unknown, not active,
    and is not reported; `getSystemIdleState()` cross-checks it.
  - The main process passes these to the renderer through one narrow,
    read-only `contextBridge` API (`attention.current()` and
    `attention.onChange(cb)`); `powerMonitor` itself is never exposed, and
    the renderer stays sandboxed and context-isolated
    ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md)). Agreed with the
    Agent-Harbor-GUI owner on 2026-11-27.

  The TUI: terminal focus events (xterm focus reporting, `CSI ? 1004 h`) and
  its last keystroke; `visible` is true while it runs.

- **ah-background** (`surface: "background"`) reports the OS login
  session's lock state and idle time for its device, and its camera
  presence when that is turned on (below), and is never a screen.
  It hands its session id to the clients it can reach locally (the desktop
  app; a TUI not running over SSH; the WebUI when the local daemon serves
  it), which echo it as `os_session_id`; its lock and idle apply only to
  those clients ([Notification-Routing.md](Notification-Routing.md)
  § Whereabouts). Under Wayland, OS idle time counts as unknown, and
  ah-background then sends `last_input_at: null` rather than a made-up
  time (approved 2026-12-04 by ZK); where the OS exposes no lock state (Linux without logind's
  `LockedHint`), `locked` is `null` (unknown), never `false` (approved
  2026-12-04 by ZK).

  It reports on every change, within 1 s of the OS announcing it or of a
  poll noticing it, and every 20 s. A change is the lock state changing,
  the idle time becoming known or unknown, or input arriving after 20 s or
  more without any; the idle time growing is not one, since the 20 s
  report carries it. Each platform's sources, read for the
  login session ah-background runs in; a source that cannot answer leaves
  its field unknown (`null`):
  - **Linux, logind** (`org.freedesktop.login1`, the session's
    `LockedHint`, `IdleHint` and `IdleSinceHint`; its `Id` is the session
    id). While `IdleHint` is false the idle time is 0. A session whose
    `Type` is `wayland` reports idle as unknown.
  - **Linux, `org.freedesktop.ScreenSaver`** on the session bus, for each
    field logind leaves unknown. An active screensaver (`GetActive`,
    `ActiveChanged`) reports `locked: true`; an inactive one reports
    `locked: null`, never `false`, because a desktop can blank its screen
    without locking it, while an active screensaver means nobody is
    watching, so away is right either way. The idle time is
    `GetSessionIdleTime` where the desktop implements it, never on a
    Wayland session (approved 2026-12-07 by ZK, notif-routing question 11).
  - **macOS:** the lock is `CGSSessionScreenIsLocked` in
    `CGSessionCopyCurrentDictionary` (absent while unlocked); the idle time
    is `CGEventSourceSecondsSinceLastEventType` over the combined session
    state and any input event; the session id is the dictionary's
    `kCGSSessionAuditIDKey`, the login session's audit session id (the
    public dictionary omits `kCGSSessionIDKey`).
  - **Windows:** the lock is the session's `SessionFlags` from
    `WTSQuerySessionInformationW` (`WTSSessionInfoEx`), unknown when it
    says `WTS_SESSIONSTATE_UNKNOWN`; the idle time is `GetLastInputInfo`
    against `GetTickCount`; the session id is the process's
    (`ProcessIdToSessionId`).

  _Approved 2026-12-07 by ZK (notif-routing A.12 back-ends). The macOS
  session id key corrected to `kCGSSessionAuditIDKey`, approved
  2026-12-07 by ZK (notif-routing question 14)._

- **Camera presence** (off by default). A device may tell whether the
  person at it is in front of the screen, from its camera. The operator
  turns it on per device, in that device's own settings, and chooses one of
  two modes. No server, route or other device can turn it on or change its
  mode.
  - **`face`: face presence, on the device.** A detector on the device
    answers only "is a face in front of this screen?" It does not
    recognise or compare faces. It keeps no frame beyond the one it is
    examining, writes nothing to disk, sends no image anywhere, and samples
    at most 4 frames a second.
  - **`operator`: operator recognition.** A recogniser answers "is the
    operator in front of this screen?" It runs only on the operator's own
    Agent Harbor inference node ([Inference-Node.md](Inference-Node.md)) or
    on an AgentHarborOS-controlled machine in Agent Harbor's
    privacy-preserving cloud (platform
    `specs/AgentHarborOS-Privacy-Preserving-Inference.md`, proposed), never
    on a third-party service.
    - The device's camera owner (§ Camera Owner) sends it frames, at most 2
      a second, only over an authenticated, encrypted connection to that
      node or machine.
    - The recogniser examines each frame in memory and keeps, logs or
      forwards none.
    - It compares against the operator's enrolment, which the operator makes
      on that node or machine. The enrolment is stored only there, and
      deleting it there removes it.
    - The recogniser answers yes or no, and nothing else returns to the
      device.
    - When the recogniser cannot be reached, the device reports no camera
      presence. It does not fall back to `face`.

  What leaves the device in either mode is one field of its attention
  report, `camera_presence`:
  - the mode;
  - `seen_at`, the last time a face (`face`) or the operator (`operator`)
    was in front of the screen. While one stays there it advances at most
    once per 5 s, like `last_input_at`.

  It is `null` whenever camera presence is off. Turning it off stops the
  device's use of the camera for presence at once (§ Camera Owner).

  On a desktop where ah-background runs, ah-background carries camera
  presence for the device, so it works with no Agent Harbor window open;
  the desktop app sends `null`. Elsewhere, the client that owns the camera
  carries it.

- **Whose report.** The authenticated user's. A single-user daemon
  authenticates nobody: there a report may name its user (`?user_id=`), and
  without one it counts for `local-user`, the id the daemon's other
  unauthenticated paths use. Notifications that should follow the user's
  whereabouts on such a daemon address that same id.
- **Privacy.** A report carries no document, path, window title,
  application name or image. Camera presence is a mode and one timestamp,
  and the broker keeps no history of it. The broker refuses a report with
  unknown fields.

_Approved 2026-11-27 by ZK (notif-routing question 1, D1: UI-Broker
M1 split, its attention half built as M1a by Notification Routing), with the
`front_end_id` rule agreed by the Front-End Surfaces owner. Camera presence
approved 2026-11-30 by ZK (notif-routing question 6, revised;
milestone Notification-Routing A.13)._

### Camera Owner

A device's camera is one resource that several features read: camera
presence (§ Client Attention Reports) and gaze from a webcam
([Eye-Tracking.md](Eye-Tracking.md), the `webcam` source). Exactly one
component per device opens the camera, the **camera owner**. Every feature
that needs frames consumes them from it, and none opens the camera itself.

- **Who owns it.** On a desktop where ah-background runs, ah-background.
  Otherwise, the Agent Harbor client with camera access: the desktop app,
  or a WebUI tab or PWA (one per browser profile; another tab asks it for
  frames).
- **When it is open.** While at least one consumer is turned on, at the
  highest frame rate any of them asks for. When the last one turns off, the
  camera closes.
- **One indicator, one stop.** The platform's camera indicator is on
  whenever the camera is open, and the owner never samples in a way that
  bypasses it. Where the camera has no indicator wired to the sensor, the
  owner shows its own while the camera is open. Agent Harbor shows one
  camera control, naming each active consumer. Stopping the camera there
  stops every consumer at once; each consumer's own switch stops only it.
- **Frames stay on the device.** The owner hands frames to consumers in
  memory, or over local IPC that only the same OS user can read. It never
  writes a frame to disk. The one exception is camera presence in
  `operator` mode, under the rules of that mode.
- **No second opener.** A consumer that finds no owner on its device asks
  the user to start one and does not open the camera itself.

_Approved 2026-11-30 by ZK (notif-routing question 6, revised)._

## 3. Operations Allowed vs. Disallowed

### Allowed Operations

1. **`presence`**: Query the user's active client, focused document, cursor coordinates (line/col), viewport, and idle duration (subject to privacy masking).
2. **`reveal_file`**: Open `<file>` at line/column in the user's active editor in **preview mode** or **side-by-side split** without stealing active keyboard focus or interrupting typing.
3. **`open_diff`**: Open a side-by-side or inline diff comparing:
   - Branch head vs base revision.
   - Snapshot $A$ vs snapshot $B$.
   - A single file's working tree diff.
4. **`comment` / `ask_code`**: Attach an interactive question or review comment to `<file>:<start_line>-<end_line>` (or diff hunk), rendered as an inline comment thread where the user can reply in-situ.
5. **`question_get`**: Fetch the complete metadata, prompt, code coordinates, and response history of a question by ID when context was compacted or dropped.
6. **`notify`**: Display a non-modal toast notification with an optional action button.
7. **`suggest_actions`** (FES-AREQ6): Propose one or more actions taken from the
   active front-end's **action vocabulary**: the actions its front-end descriptor
   advertises (opening a resource by URL, showing a panel, arranging a layout),
   each with arguments. The front-end shows them as one non-modal approval card
   (approve all, approve one, dismiss), with the agent's one-line reason. On
   approval the front-end performs them as if the user had invoked them, so an
   approved action may open a tab or move focus: the user's click is the
   consent the focus rule asks for. Actions the user's configuration
   auto-approves (`auto_approve_actions` below) are performed without the card
   and listed afterwards in the session's activity. An action the active
   front-end does not advertise is refused with the reason.

### Disallowed & Forbidden Operations

1. **Focus Manipulation (`focus_task`, `steal_focus`)**: Agents MUST NOT switch the active tab, steal keyboard focus, or move the user's cursor while they are actively typing.
2. **Arbitrary Status-Line Writes**: Agents MUST NOT arbitrarily overwrite the IDE/WebUI status bar. The top bar is reserved for structured progress indicators and deterministic summaries.
3. **Direct Buffer Mutation**: Agents MUST NOT insert characters into the user's active uncommitted editor buffers. All changes are authored in copy-on-write branches and presented as diffs.
4. **Window / Tab Teardown**: Agents MUST NOT close user buffers or terminate user terminal panes.

---

## 4. Code-Anchored Feedback Threads & Question Retrieval

### Extending the Feedback Subsystem

The UI Broker extends the existing Feedback Subsystem ([`specs/Agent-Feedback.md`](Agent-Feedback.md) & [`crates/ah-rest-api-contract/src/types.rs`](../crates/ah-rest-api-contract/src/types.rs)):

When an agent creates a feedback request or question anchored to code, `CreateFeedbackRequest` includes optional `target_coordinates`:

```jsonc
{
  "taskId": "task-auth-refactor",
  "feedbackType": "question", // "question" | "options" | "confirmation"
  "question": "Is the token expiration check safe against clock skew here?",
  "targetCoordinates": {
    "filePath": "crates/ah-auth/src/token.rs",
    "diffId": "diff-auth-head-base", // optional: anchors to diff view
    "startLine": 84,
    "endLine": 96,
    "startCol": 1,
    "endCol": 32,
    "snapshotId": "snap-98f12",
  },
  "options": [
    // optional structured choices
    { "id": "opt_safe", "label": "Yes, clock skew is handled by the broker" },
    { "id": "opt_add_leeway", "label": "No, add a 30s leeway buffer" },
  ],
}
```

### Rendering as an Inline Comment Thread

When `targetCoordinates` are present:

1. The client adapter (VS Code extension, WebUI diff/file viewer, Neovim) renders an **inline comment thread widget** between `startLine` and `endLine`.
2. The widget displays the agent's prompt, any options, and an inline reply textarea.
3. The user can type a reply or click an option directly in the editor buffer.
4. When submitted, the response is posted to `POST /api/v1/tasks/{taskId}/feedback/{feedbackId}/respond`.
5. The response event is delivered back to the agent session over the notification channel, citing `question_id`, `feedback_id`, and `target_coordinates`.

### Re-Hydrating Question Context (`ah agent question get`)

When long-running agents undergo context compaction ([`specs/Coordinator-Agent.md`](Coordinator-Agent.md) § "Context compaction") or lose prior turn details, they can query the full state of any question:

- **REST**: `GET /api/v1/sessions/{id}/questions/{question_id}` (or `GET /api/v1/tasks/{taskId}/feedback/{feedbackId}`)
- **CLI**: `ah agent question get <QUESTION_ID> [--json]`

Returns the complete record: original prompt, target file and line range, diff context, options, creation timestamp, and the user's response.

---

## 5. Pluggable Progress Indicator & Popup Architecture

In multi-milestone and complex tasks ([`specs/WebUI-PRD.md`](WebUI-PRD.md) § "Breadcrumb Bar"):

1. The top bar displays a compact, clickable progress indicator (e.g. `2/5 milestones`).
2. Clicking the indicator opens an expanded **Task Progress Viewer** popup showing detailed per-milestone checklists, passing/pending tests, and child sessions.

### Custom SolidJS Components in Program Mode (`--loop=program`)

When an agent runs in `--loop=program` ([`specs/ah-lib/ah-lib-overview.md`](ah-lib/ah-lib-overview.md) §5), the authoring agent is not limited to static metadata. The agent can **implement custom SolidJS components** that the host WebUI dynamically mounts into both indicator surfaces:

```
┌─────────────────────────────────────────────────────────────────────────────┐
│ WebUI Top Breadcrumb Bar                                                    │
│ [Task: Auth] [Branch: auth-fix]  ┌───────────────────────┐  [Running]  [⚙]  │
│                                  │ TopBarIndicator (Slot)│                  │
│                                  └───────────┬───────────┘                  │
└──────────────────────────────────────────────┼──────────────────────────────┘
                                               │ (click triggers)
                                               ▼
┌─────────────────────────────────────────────────────────────────────────────┐
│ On-Demand Detail Modal / Popup                                              │
│ ┌─────────────────────────────────────────────────────────────────────────┐ │
│ │ ProgressPopup (Slot)                                                    │ │
│ │                                                                         │ │
│ │  Custom Stage DAG / Live Verification Matrix / Interactive Telemetry   │ │
│ │                                                                         │ │
│ └─────────────────────────────────────────────────────────────────────────┘ │
└─────────────────────────────────────────────────────────────────────────────┘
```

#### 1. The Two Mounting Slots

- **Slot 1: Top-Bar Indicator (`TopBarIndicator`)**:
  A compact SolidJS component mounted directly in the top breadcrumb bar.
  - Height: ~28–32px inline area.
  - Ideal for custom progress meters, multi-stage step pills, mini sparklines, or live test counter badges.
  - Must remain unobtrusive and avoid layout shifts.
- **Slot 2: On-Demand Detail Popup (`ProgressPopup`)**:
  A rich SolidJS component mounted inside the popup modal when the user clicks or invokes the top-bar indicator.
  - Dimensions: up to `max-w-2xl` and `max-h-[80vh]` scrollable container.
  - Ideal for interactive DAG visualization, phase-by-phase status cards, live test output logs, and actionable buttons.

#### 2. Authoring Workspace Structure (`.ah/program-authoring/`)

When `prepareAuthoringWorkspace()` scaffolds the authoring directory, it provides ready-to-edit SolidJS components:

```
.ah/program-authoring/
├── package.json              # Includes "build:ui": "vite build --config vite.ui.config.ts"
├── vite.ui.config.ts         # Bundles src/ui into dist/ui.js (formats as ESM, externalizes "solid-js")
├── src/
│   ├── index.mjs             # Workflow program orchestrator
│   └── ui/
│       ├── index.tsx         # Exports TopBarIndicator and ProgressPopup
│       ├── TopBarIndicator.tsx # Compact SolidJS top-bar component
│       ├── ProgressPopup.tsx   # Expanded SolidJS modal component
│       └── types.ts          # Shared custom state interface
└── dist/
    └── ui.js                 # Compiled standalone ESM module
```

#### 3. Component Contract & Props Specification

Custom components import SolidJS primitives from standard `'solid-js'` and receive strongly-typed props:

```typescript
import type { JSX, Accessor } from 'solid-js';

export interface TaskIndicatorProps<TState = unknown> {
  task: {
    id: string;
    name: string;
    status: 'running' | 'paused' | 'completed' | 'failed';
    workingCopy: string;
  };
  /** Reactive accessor returning custom state emitted by the workflow program */
  state: Accessor<TState>;
  /** Trigger opening the detailed ProgressPopup */
  openPopup: () => void;
}

export interface TaskPopupProps<TState = unknown> {
  task: {
    id: string;
    name: string;
    status: 'running' | 'paused' | 'completed' | 'failed';
    workingCopy: string;
  };
  /** Reactive accessor returning custom state emitted by the workflow program */
  state: Accessor<TState>;
  /** Close the modal popup */
  close: () => void;
  /** Action helpers dispatched through the Agent Harbor UI Broker */
  actions: {
    revealFile: (path: string, line?: number) => void;
    openDiff: (baseRevision: string, headRevision: string) => void;
    dispatchWorkflowAction: (action: string, payload?: unknown) => Promise<void>;
  };
}

// Example TopBarIndicator export:
export function TopBarIndicator(props: TaskIndicatorProps<MyState>): JSX.Element {
  return (
    <button
      onClick={props.openPopup}
      class="flex items-center gap-2 px-2.5 py-1 rounded-md bg-surface-base hover:bg-surface-hover border border-bdr text-xs font-mono transition-colors"
    >
      <span class="text-cyan-400">{props.state()?.currentStage ?? 'Running'}</span>
      <span class="text-muted">({props.state()?.passedTests ?? 0}/{props.state()?.totalTests ?? 0})</span>
    </button>
  );
}

// Example ProgressPopup export:
export function ProgressPopup(props: TaskPopupProps<MyState>): JSX.Element {
  return (
    <div class="p-6 space-y-4">
      <div class="flex items-center justify-between border-b border-bdr pb-3">
        <h3 class="text-sm font-semibold text-primary">Custom Workflow Telemetry</h3>
        <button onClick={props.close} class="text-muted hover:text-primary">✕</button>
      </div>
      {/* Custom DAG, interactive cards, or stage metrics */}
    </div>
  );
}
```

#### 4. Real-Time State Synchronization Pipeline

The running program workflow publishes custom indicator state without touching UI bundle files:

1. **Workflow Emits State**:
   Inside the program script (e.g. `task-loop.mjs`), the workflow invokes the SDK:

   ```javascript
   import { workflow } from '@agent-harbor/workflow-sdk';

   await workflow.setIndicatorState({
     currentStage: 'Security Review',
     passedTests: 18,
     totalTests: 18,
     activeReviewers: ['Security-Reviewer', 'Architecture-Layering-Reviewer'],
   });
   ```

2. **Server Ingestion**: The state payload is posted to `POST /api/v1/tasks/{id}/ui/indicator-state`.
3. **SSE Broadcast**: The server broadcasts an `indicator_state_updated` event over `/api/v1/ui/stream`.
4. **Reactive SolidJS Signal**: The WebUI updates the internal `state` signal driving `props.state()`. The custom SolidJS components reactively update DOM nodes with zero full-component re-renders.

#### 5. Dynamic Module Serving & WebUI Mounting

1. **Serving the Bundle**:
   The compiled bundle is served by the Agent Harbor REST server at `GET /api/v1/tasks/{id}/ui/indicator.js` with content type `application/javascript`.
2. **Shared SolidJS Runtime**:
   The bundle externalizes `solid-js` (`import { createSignal } from 'solid-js'`). When imported in the browser, the WebUI provides its shared SolidJS module instance via browser import maps or dynamic loader bindings, ensuring signals and reactive graphs share the identical runtime context.
3. **Resilience & Error Boundary**:
   The host WebUI mounts custom components wrapped in a SolidJS `<ErrorBoundary>`:
   ```tsx
   <ErrorBoundary fallback={err => <DefaultMilestoneIndicator error={err} />}>
     <Dynamic component={customModule()?.TopBarIndicator} {...props} />
   </ErrorBoundary>
   ```
   If a custom component throws an exception during rendering, the top bar logs the failure to session diagnostics and immediately falls back to the default `MilestoneTracker` indicator. The WebUI never crashes.
4. **Headless & Non-Web Fallback**:
   In environments that do not render web UI (VS Code native status bar, Neovim, CLI/TUI), the UI Broker reads the optional `state.summaryText` string or resolves via the deterministic summary precedence.

---

### Deterministic Session Summary Precedence

Next to the progress indicator, the top bar renders a concise one-sentence summary of the current session state. Because this surface must remain truthful and clean, it is resolved via strict precedence:

```
┌─────────────────────────────────────────────────────────────┐
│ 1. Milestone Executive Summary                              │
│    (:executive_summary: from active .milestones.org file)   │
└──────────────────────────────┬──────────────────────────────┘
                               │ (if absent)
                               ▼
┌─────────────────────────────────────────────────────────────┐
│ 2. Upstream Agent Recap                                     │
│    (Intercepted by llm-api-proxy from Claude / Codex)       │
└──────────────────────────────┬──────────────────────────────┘
                               │ (if absent)
                               ▼
┌─────────────────────────────────────────────────────────────┐
│ 3. Default Task Title / Role Summary                        │
└─────────────────────────────────────────────────────────────┘
```

1. **Milestone Executive Summary (Highest Precedence)**:
   If the active task is executing against a milestone file (e.g. `milestones/*.milestones.org`), the `:executive_summary:` property of the current milestone is displayed.
2. **Upstream Agent Recap (Fallback)**:
   Modern agents like Claude Code and Codex generate session summaries and turn recaps. The Agent Harbor LLM API Proxy ([`crates/llm-api-proxy`](../crates/llm-api-proxy)) intercepts these upstream events and exposes the latest recap.
3. **Default Role / Task Description (Final Fallback)**.

Because status and summaries are managed deterministically through these channels, agents are **denied arbitrary status-bar write access**.

---

## 6. REST API Endpoints

| Method | Endpoint                                        | Description                                                             |
| ------ | ----------------------------------------------- | ----------------------------------------------------------------------- |
| `GET`  | `/api/v1/sessions/{id}/ui/presence`             | Query user presence coordinates, active document, and idle state.       |
| `POST` | `/api/v1/sessions/{id}/ui/reveal-file`          | Open file at line/col in preview or side-by-side split.                 |
| `POST` | `/api/v1/sessions/{id}/ui/open-diff`            | Open a side-by-side or inline diff comparison in user's active UI.      |
| `POST` | `/api/v1/sessions/{id}/ui/notify`               | Show non-intrusive notification toast.                                  |
| `GET`  | `/api/v1/sessions/{id}/questions/{question_id}` | Fetch full details, coordinates, and reply history for a question.      |
| `GET`  | `/api/v1/tasks/{id}/ui/indicator.js`            | Serve compiled SolidJS ESM module for custom indicator and popup.       |
| `POST` | `/api/v1/tasks/{id}/ui/indicator-state`         | Publish real-time custom indicator state from running workflow.         |
| `GET`  | `/api/v1/tasks/{id}/ui/indicator-state`         | Query current custom indicator state snapshot.                          |
| `PUT`  | `/api/v1/ui/clients/{client_id}`                | Client attention report (§ Client Attention Reports); `DELETE` ends it. |
| `GET`  | `/api/v1/ui/stream`                             | SSE stream used by UI client adapters for telemetry and viewing RPCs.   |

---

## 7. Configuration Schema

```toml
[ui_broker]
# Global operational mode: "disabled", "read-only", "dynamic", "pre-granted"
mode = "dynamic"

# Roles allowed to introspect presence and request viewing/comment actions
allowed_roles = ["manager", "supervisor", "coordinator"]

# Pre-approved actions that execute without interactive prompts in dynamic mode
allowed_actions = ["reveal_file", "open_diff", "comment", "notify", "suggest_actions"]

# Front-end actions a suggest_actions request may perform without the approval
# card, as "<front-end id>:<action id>" (FES-AREQ6); empty means always ask
auto_approve_actions = []

# Maximum idle duration (seconds) before reporting presence_status = "idle"
idle_threshold_seconds = 180

# Strip and mask file paths outside current workspace/repo
mask_external_paths = true

# Strip external application and browser window titles
redact_window_titles = true

# Allow remote executors to broker viewing commands to local clients
allow_remote_executors = true
```
