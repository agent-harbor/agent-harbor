---
title: VS Code Extension — Product Requirements and UI Specification
status: proposed
last_updated: 2026-05-18
---

# VS Code Extension PRD

## Summary

A VS Code extension that surfaces Agent Harbor's task management and live agent-activity views inside the editor, packaged so the **same SolidJS components and ViewModels that render those views in the [WebUI](../WebUI-PRD.md) are reused inside a docked sidebar**. The sidebar looks and behaves like the GitHub Copilot Chat sidebar but is wired to the local `ah webui` daemon. Selecting an active task opens, focuses, or adds that task's AgentHarborFS branch as a normal VS Code workspace or a BranchFS protocol workspace; non-focused snapshots and cautious cross-task views remain available as read-only previews.

The extension targets stock VS Code, VSCodium, Cursor, and Windsurf — anything that loads VS Code extensions and ships a recent enough API. The build artifact is a single `.vsix`.

## Goals

- Engineers monitoring or steering agent work never have to leave VS Code to do the routine operations they would otherwise do in the WebUI. [status:proposed]
- A single source of truth for the activity-timeline UI: the SolidJS components live in `webui/app/src/components/task-details/`, and both the WebUI and the extension consume them. [status:proposed]
- A single source of truth for the data model: both clients consume `@agent-harbor/rest-client` and `@agent-harbor/sse-client` from [`js-libs/`](../../js-libs/). [status:proposed]
- Switching the focused task gives the user a coherent branch-rooted editor surface for that task, including file explorer, git/SCM state, terminal CWD, and search scope. [status:proposed]
- Works against a locally running `ah webui` daemon on macOS, Linux, and Windows. [status:proposed]

## Non-Goals

- Replacing the existing diff/review tooling inside VS Code; the extension links _into_ VS Code's built-in diff viewer and Source Control panel rather than reimplementing them. [status:proposed]
- Authenticating to remote Agent Harbor clusters in the MVP — the MVP assumes a local daemon. Remote-cluster support is deferred (see [Open Questions](#open-questions)). [status:proposed]
- Cloud / web variants (github.dev, vscode.dev, Cursor cloud workspaces). [status:proposed]
- Hosting a chat-with-the-LLM input that bypasses Agent Harbor's task model. Every conversation must materialize as a task. [status:proposed]

## Related Documents

- [Editor Support Overview](Editor-Support.md) — shared feature set across editor families.
- [WebUI PRD](../WebUI-PRD.md) — the surface the extension mirrors.
- [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) — timeline cards, theme, keyboard model. The extension reuses the same activity-card vocabulary.
- [Design System — WebUI Design Brief](../Design-System/WebUI-Design-Brief.md) — visual review criteria. Adapted to VS Code's theme variables in this PRD.
- [AgentHarborFS Branch-Directory Architecture](../AgentHarborFS/Branch-Directory-Architecture.md) — the filesystem model behind task-to-workspace coupling.
- [AgentHarborFS Per-process FS Mounts](../AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md) — explicit on what AgentHarborFS does _not_ support, which constrains the design below.
- [REST API](../REST-Service/API.md) — endpoints consumed.
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md) — `ah://` deep links the extension registers as a URI handler.
- [Agent Harbor GUI](../Agent-Harbor-GUI.md) — PID-file/port discovery convention.

## Audience

- **Engineering Operator**: runs many agents in parallel; needs a single editor window to monitor and steer them.
- **Reviewer**: focuses on inspecting an agent's diffs and answering its questions; needs the activity timeline and the diff viewer side-by-side.
- **Project Owner**: dips in occasionally to start a task and check on progress; needs the New Task button to be one click away.

## Key Use Cases

1. **Start a task without leaving the editor.** Click _New Task_ in the sidebar → fill in prompt, repository, agents → submit. The new task appears in the Active Tasks accordion and (optionally) becomes the focused task. [status:proposed]
2. **Watch live agent activity.** Select a task in the accordion → the activity timeline in the sidebar streams `thought`, `ran`, `edited`, `read`, `completed`, `user`, `plan`, `llm_request` cards from the daemon's SSE feed. [status:proposed]
3. **Switch between several agents working the same task.** A task with multiple sessions (e.g. implementation + code-review) has a stream picker at the top of the timeline that swaps which session's events render. [status:proposed]
4. **Inspect changed files on the task's branch.** Select a task → the editor's Source Control panel shows the modified files on that task's AgentHarborFS branch; clicking a file opens VS Code's built-in diff against the task's base. [status:proposed]
5. **Answer an agent's question.** A task in the "input required" state pulses in the accordion; clicking it focuses the timeline and surfaces the question with a reply input. The same modal experience documented in the WebUI PRD's _Input Required Modal_. [status:proposed]
6. **Switch focused task.** Click a different task in the accordion → either the current window re-roots to the new task's branch (if it is already a sibling worktree), or the editor surfaces a _"Open task in new window"_ action (the recommended path; see [Task-to-Workspace Coupling](#task-to-workspace-coupling)). [status:proposed]
7. **Open Agent Harbor from a deep link.** A teammate shares an `ah://task/<id>` URL → the OS routes it through the extension's `vscode://` URI handler → the extension opens the corresponding task window. [status:proposed]

## Sidebar UI

The sidebar is a single VS Code [Webview View](https://code.visualstudio.com/api/references/vscode-api#window.registerWebviewViewProvider) contributed to its own Activity Bar container so it gets a dedicated icon next to Explorer / Search / Source Control. The view is rendered by a SolidJS app loaded into the webview.

### Anatomy (top to bottom)

```
┌─────────────────────────────────────────────┐
│  ⊕  New Task                          [⚙]   │  ← Header row
├─────────────────────────────────────────────┤
│  ▾ Active Tasks (12)             [filter ▾] │  ← Accordion header
│   ● task-A · Implement OIDC … needs input!  │
│   ● task-B · Refactor parser …              │
│   ● task-C · Bench: agentharborfs throughput      │
│   ◐ task-D · Pending review                 │
│   ✓ task-E · Merged 2h ago                  │
│   …                                          │
├─────────────────────────────────────────────┤
│  task-B · Refactor parser                   │  ← Focused task header
│  3 agents running  ·  Stream: implementer ▾ │
├─────────────────────────────────────────────┤
│  ┌─────────────────────────────────────┐    │
│  │ thought  Reading tokenizer.rs       │    │  ← Activity timeline
│  │ read     src/lex/tokenizer.rs       │    │     (the shared
│  │ ran      cargo test -p lex          │    │      <ActivityTimeline>)
│  │ edited   src/lex/tokenizer.rs +12-3 │    │
│  │ plan     Replace state-machine …    │    │
│  │ user     Use the simpler peekable…  │    │
│  │ …                                    │    │
│  └─────────────────────────────────────┘    │
├─────────────────────────────────────────────┤
│  [ Type a reply to the agent…         ⏎ ]   │  ← Chat input (when
└─────────────────────────────────────────────┘     applicable)
```

### Header row [status:proposed]

- **New Task button** (`⊕`, left-aligned). Opens a [task entry](#task-entry-flow) panel inline in the sidebar. Keyboard shortcut: `Ctrl/Cmd+Shift+T` (configurable).
- **Settings cog** (right-aligned). Opens the extension's settings page (which delegates to VS Code's settings UI, see [Configuration](#configuration)).

### Active Tasks accordion [status:proposed]

The accordion mirrors the WebUI dashboard's session list:

- **Collapsed state**: a single row showing the section title, the count of visible tasks (matching the current filter), and a chevron. Clicking the row toggles expansion; clicking the count opens a dropdown that lets the user pick a task without expanding the section. This is the same dual collapsed-row/dropdown affordance the WebUI Task Details page uses for its _Changed Files_ list. [status:proposed]
- **Expanded state**: a virtualized list of task rows. Each row has:
  - Status indicator: `●` running (cyan), `◐` waiting on input (amber), `✓` completed, `✗` failed, `·` queued/paused. Mapped from the same semantic enums the WebUI ViewModels expose.
  - Task title (one line, truncated with ellipsis).
  - Optional inline badge: `needs input!`, `merged`, `N comments`.
  - **Row actions** on hover (and via keyboard menu): _Focus this task_ (default on click; opens/focuses a branch window, focuses/adds a workspace folder, or focuses/replaces a BranchFS protocol workspace), _Open in new window_ (`vscode.openFolder(branchUri, { forceNewWindow: true })` — always available regardless of `workspaceMode`), _Open in WebUI_, _Stop / pause_. The "Open in new window" action is the recommended way to keep a side-by-side view of two tasks.
- **Filter button** (top-right of the accordion header). Opens a small popover with the WebUI's standard filter set: by status, by repository, by agent.
- **Drag-to-resize**: vertical resize handle at the bottom of the accordion controls how many task rows are shown before scrolling. State persisted per workspace via VS Code's `Memento` storage.
- **Order**: blocked-on-input first, then running, then queued, then completed (matching the WebUI Input-Required ordering rules).

### Focused-task header [status:proposed]

Shows the focused task's title (full, wrapping if necessary), a _running agents_ counter (e.g. "3 agents running"), and a **stream picker** dropdown for selecting which of the task's sessions feeds the timeline (e.g. implementation / code-review / follow-up). When a task has a single session, the picker is hidden.

A small _Open in WebUI_ link icon opens the task's WebUI page in the browser; useful when the user wants the full multi-pane layout for review work.

### Activity timeline [status:proposed]

This is the same `<ActivityTimeline>` SolidJS component that renders on the WebUI Task Details page, parameterized by a session id. It consumes the `useActivityTimeline(sessionId)` hook, which subscribes to SSE events via the shared SSE client and converts them to activity-card view-models. The card types, layout, theme, syntax highlighting, and keyboard navigation rules come from the [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) / WebUI implementation; this spec does not duplicate them.

VS Code-specific affordances:

- Colors are mapped to VS Code theme variables (`var(--vscode-editor-foreground)`, `var(--vscode-textLink-foreground)`, `var(--vscode-charts-*)`) so the timeline follows the user's theme.
- Clicking a `read` or `edited` card opens the referenced file in the editor at the line/range cited by the card. If the file is on a different task's branch than the current workspace, see the _Cross-task file open_ section below.
- Clicking a `ran` card opens a read-only output panel docked in the bottom panel.

### Reply input [status:proposed]

Pinned to the bottom of the sidebar when the focused task is in a state that accepts user replies (`needs input`, `feedback requested`, or `running` with no blocking question). Multiline, with `Cmd/Ctrl+Enter` to submit. Voice input in the modes the WebUI offers (click-to-talk, hold-to-talk, always-on), through the webview's `getUserMedia` and the daemon's transcription endpoint. The ASR prompt and the anchors come from the editor: the identifiers in the visible ranges of the visible editors, and the cursor and selection (`TextEditor.visibleRanges`, `TextEditor.selection`), or gaze context when enabled ([Eye Tracking](../Eye-Tracking.md)). What was understood is shown as a read-back in the reply input, corrections marked, and sent only on OK ([Voice Read-Back](../Voice-Read-Back.md)). (`TextEditor.visibleRanges` and `TextEditor.selection`: <https://code.visualstudio.com/api/references/vscode-api#TextEditor>; approved 2026-11-21 by Zahary Karadjov.) [status:proposed]

## Task Entry Flow

The _New Task_ button opens an entry panel inline in the sidebar (replacing the timeline view until dismissed):

```
┌─────────────────────────────────────────────┐
│  ←  New Task                                 │
├─────────────────────────────────────────────┤
│  Prompt                                      │
│  ┌─────────────────────────────────────┐    │
│  │ Describe the change…                │    │
│  │                                      │    │
│  └─────────────────────────────────────┘    │
│  Repository    [ <auto-detected from CWD> ▾]│
│  Base branch   [ main                     ▾]│
│  Agents        [ +1 claude  +1 codex     +] │
│  Runtime       [ local-agentharborfs            ▾]│
│  Delivery      [ pull-request             ▾]│
│                                              │
│  [ Save Draft ]              [ Start Task ] │
└─────────────────────────────────────────────┘
```

The form is the same `<DraftTaskCard>` SolidJS component from the WebUI's task feed, with two differences: [status:proposed]

1. The _Repository_ dropdown defaults to the repository hosting the currently open VS Code workspace (if any), discovered via `vscode.git`'s API or `git rev-parse`.
2. The form supports an "open in this window" toggle. When on (default for users in a single-window workflow), submitting the task will, after the daemon creates the AgentHarborFS branch, open that branch in the current window (see [Task-to-Workspace Coupling](#task-to-workspace-coupling)); when off, the task is created but the window stays put.

## Architecture

The extension is split into two processes, joined by VS Code's webview message channel:

```
┌──────────────────────────── VS Code window ────────────────────────────┐
│                                                                         │
│  ┌───────── Webview ────────┐        ┌─── Extension host (Node) ───┐    │
│  │  SolidJS app             │ ◀────▶ │  Daemon client (TS)          │    │
│  │  - <ActivityTimeline>    │  postMsg│  - REST via rest-client      │    │
│  │  - <ActiveTasksAccordion>│        │  - SSE via sse-client        │    │
│  │  - <DraftTaskCard>       │        │  FileSystemProvider          │    │
│  │  - shared ViewModels     │        │  SourceControlProvider       │    │
│  │  - shared services/      │        │  TreeView (fallback)         │    │
│  │    sse-manager facade    │        │  StatusBarItem               │    │
│  └──────────────────────────┘        │  UriHandler (ah://)          │    │
│                                       │  Commands                    │    │
│                                       └──────────────────────────────┘    │
│                                                                         │
└──────────────────────────────┬──────────────────────────────────────────┘
                               │ HTTP + SSE on loopback
                               ▼
                       ┌───────────────┐
                       │  ah webui     │
                       │  daemon       │
                       └───────────────┘
```

### Shared code with the WebUI [status:proposed]

The repository will grow a new package `webui/shared/` (already scaffolded — see [webui/shared/](../../webui/shared/)) that exports:

- **ViewModels** — moved from `webui/app/src/viewmodel/` into the shared package. The shared package depends only on SolidJS, `@agent-harbor/rest-client`, `@agent-harbor/sse-client`, and `effect`. No SolidStart, no Vite-server-only modules, no Node-only modules.
- **Pure-Solid components** — moved from `webui/app/src/components/task-details/` and `webui/app/src/components/task-feed/` into the shared package, _with_ a small carve-out for components that pull in SolidStart-only modules (which stay app-only and are wrapped by the app, not consumed by the extension).
- **Contexts** that wrap services (`SessionContext`, `DraftContext`, `ToastContext`, `ThemeContext`) — moved into shared, parameterized by service implementations injected via `effect` Layers (already the pattern in `LiveStore`).
- **Service interfaces** (`ApiClient`, `SseManager`, `Clock`, `Storage`) — the _interfaces_ live in shared; both the WebUI app and the extension provide their own implementations of `Storage` (Vite/browser localStorage vs. VS Code `Memento`) and `Clock` (browser vs. Node host).

Both the WebUI app and the VS Code extension's webview consume `@agent-harbor/webui-shared` as a workspace package. The result: a feature added to the activity timeline ships in both clients with no parallel implementation.

> [status:proposed] **Refactor scope**. Extracting `webui/shared/` is a prerequisite milestone; it touches code today in `webui/app/src/`. Open question: should the extraction land before, alongside, or after the extension MVP? See [Open Questions](#open-questions).

### Webview boundary [status:proposed]

The webview is a sandboxed Chromium iframe. It cannot perform network I/O directly — every REST and SSE call is proxied through the extension host via `postMessage`. The webview imports a thin `WebviewApiClient` and `WebviewSseManager` (implementing the shared `ApiClient` / `SseManager` interfaces) that forward calls over `postMessage` and resolve on the host's reply. The host owns the actual `EventSource` / `fetch` and a small request-id-to-promise map.

Webview CSP: `default-src 'none'; script-src ${webview.cspSource} 'nonce-XXX'; style-src ${webview.cspSource} 'unsafe-inline'; img-src ${webview.cspSource} https: data:; font-src ${webview.cspSource};`. Bundles are loaded via `webview.asWebviewUri()` with a fresh nonce per load. Webview state survives sidebar hide/show because `retainContextWhenHidden: true` is set on the view options.

### Build & bundling [status:proposed]

Two Vite configs, both driven from `electron-app`-style npm scripts in `ide-plugins/vscode/`:

1. `vite.config.extension.ts` — `build.lib`, `format: 'cjs'`, `target: 'node20'`, `external: ['vscode']`. Output: `dist/extension.js`.
2. `vite.config.webview.ts` — `target: 'es2022'`, `format: 'esm'`, plugin `vite-plugin-solid`, plugin to inline CSS, plugin to write a hashed manifest. Output: `dist/webview/index.html`, `dist/webview/index-<hash>.js`, `dist/webview/index-<hash>.css`.

Development uses VS Code's extension-debug task plus a Vite dev server for the webview HMR ([@tomjs/vite-plugin-vscode](https://www.npmjs.com/package/@tomjs/vite-plugin-vscode)-style wiring, configured for SolidJS via `vite-plugin-solid`). [status:proposed]

### Surface choice: bespoke webview vs Agent HQ integration [status:proposed]

VS Code 1.107 shipped **Agent HQ** ([blog](https://code.visualstudio.com/blogs/2025/11/03/unified-agent-experience)) and a proposed extension API, [`vscode.proposed.chatSessionsProvider`](https://github.com/microsoft/vscode/blob/main/src/vscode-dts/vscode.proposed.chatSessionsProvider.d.ts), that lets a third-party agent backend slot into the same UI as Copilot's built-in agents. Anthropic's Claude integration has adopted it (issue [microsoft/vscode#288459](https://github.com/microsoft/vscode/issues/288459), closed). agent-harbor therefore has a choice — and we plan to support both — between two presentation surfaces for the same underlying ViewModels:

1. **Bespoke webview sidebar** (the spec's primary surface) — full design control, SolidJS components shared with the WebUI, works on stable VS Code, available on VSCodium/Cursor/Windsurf forks that don't necessarily ship the proposed Agent HQ APIs.
2. **Agent HQ integration via `chatSessionsProvider`** — agent-harbor's tasks appear in the user's existing Chat view's sessions list, alongside Copilot and Claude sessions; the user gets agent-harbor without installing a separate sidebar. Available on VS Code Insiders and stable once the API ships.

Both surfaces consume the same shared `webui/shared/` ViewModels. The differences are presentational:

| Concern                 | Bespoke webview (Models A/B/C/D primary)         | Agent HQ integration (Insiders+)                                                                                                                             |
| ----------------------- | ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Sidebar / panel         | Custom webview in our own Activity Bar container | Sessions list inside the built-in Chat view; configurable via `chat.viewSessions.enabled` / `agentSessionsViewLocation`                                      |
| Task entry              | Inline panel in the sidebar                      | Built-in chat-session new-session picker (`createChatSessionItemController` `newSessionMenuActions`)                                                         |
| Activity timeline       | `<ActivityTimeline>` SolidJS component           | Chat editor tab rendered by `registerChatSessionContentProvider`; activity cards mapped onto chat-style messages                                             |
| Status indicators       | Custom status pills                              | `ChatSessionStatus` (`InProgress` / `NeedsInput` / `Completed` / `Failed`) — same semantic enum the WebUI ViewModels already expose, renamed at the boundary |
| Changed files           | Custom panel inside our sidebar                  | `ChatSessionChangedFile[]` surfaced in Agent HQ's right-hand Changes panel                                                                                   |
| Interruption / reply    | Reply input inside our sidebar                   | Standard chat input; `ChatSessionCapabilities.supportsInterruptions` advertised by our provider                                                              |
| Open task in new window | `vscode.openFolder(...)` on row action           | Existing right-click → _Open in New Window_ item on `ChatSessionItem`                                                                                        |

The mapping from agent-harbor concepts to the API:

- **Task** → `ChatSessionItem` with `id` = task id, `label` = task title, `status` mapped from the WebUI's task-status enum. A `stopped` or `interrupted` session is not a failure: it has no `ChatSessionStatus` (the enum has no such value) and its description and tooltip say `Stopped` or `Interrupted`, with `resumable` (operator decision, 2026-11-12, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 5). The tooltip names the resume action when it applies; the item's metadata carries `daemonStatus`, `stateLabel` and `resumable`. [status:implemented]
- **Resume** (amended 2026-11-14 when building the rule above) → the `Agent Harbor: Resume Session` command (`agentHarbor.chatSessions.resume`), contributed to the item's context menu (`chat/chatSessions`, `when: chatSessionType == agent-harbor`), where VS Code passes the `ChatSessionItem`, and to the command palette, where it offers a quick-pick of the resumable tasks. It sends `POST /api/v1/sessions/{id}/resume` through the REST client (`ApiClient.resumeSession`) for the task's newest resumable session (an explicit `resumable` boolean on a session decides; otherwise `stopped` and `interrupted`), and refuses any other task, including one with a session still live, with a warning and no request. The API has no per-item context value, so the menu entry shows on every Agent Harbor item and the refusal covers the rest. The command takes the item VS Code passes, the raw `{ session, $mid }` context it passes when it cannot map the argument back to an item (`session.resource`, `session.id`), or a task id. It waits up to 90 s for the daemon, which answers only once the session is launched; past that it says it stopped waiting and the server may not have finished the resume (the daemon runs it inside the request, so it may stop partway once the client stops waiting), and refreshes. A paused or pausing task has no `ChatSessionStatus` (the server classes both as dormant) and says `Paused` / `Pausing` in its description; it is not resumable here and blocks a sibling's resume. [status:implemented]
- **Both surfaces** (amended 2026-11-14): the bespoke sidebar webview, the default surface, follows the same rules (`src/session-state.ts`). A stopped or interrupted task's row and focused-task status pill show `Stopped` / `Interrupted` with a `resumable` marker and a Resume button instead of the raw status; the button asks the extension host (`resumeTask`) to run `agentHarbor.chatSessions.resume` for the task. Every other task keeps the shared accordion view model's status. [status:implemented]
- **Session within a task** → either a sub-`ChatSessionItem` or surfaced via the stream picker; the API does not yet model sub-sessions cleanly, so multi-agent tasks initially expose only the primary session here.
- **Activity timeline** → `registerChatSessionContentProvider` returning a `ChatSession` whose history we synthesize from the SSE event stream (thought/ran/edited/read/completed mapped onto chat-style messages with rich content blocks).
- **Changed files** → `ChatSessionChangedFile[]` updated from the modified-files stream the WebUI already tracks.
- **New task picker** → `ChatSessionItemController.newSessionMenuActions` mapped onto agent-harbor's task-entry flow.

What the chat-sessions API **does not** give us (and what we therefore keep in the bespoke webview):

- A first-class link between a `ChatSessionItem` and a workspace folder / worktree. Triggering Model D (multi-root) is via a context-menu command on the session, not a capability flag on the API. Same for Model A's "open in new window" and Model B's BranchFS protocol-workspace command.
- A way to render the rich diff / hero-card / code-edit-inline-view that the WebUI Task Details page does. Those richer cards remain in the bespoke webview; the chat-session content is a flattened textual log.
- Customization of the right-hand Changes panel — limited to listing files via `ChatSessionChangedFile`. The bespoke webview retains the WebUI's richer diff/review surface.

We therefore ship both. Users on plain stable VS Code see only the bespoke webview. Users on Insiders (or stable, once the API graduates) see _both_: the chat-sessions integration acts as the "drive-by glance" surface (visible from any chat the user is already in), and the bespoke webview is the "deep work" surface. Both reflect the same task list, the same statuses, the same daemon — the user picks whichever surface fits the moment.

When the chat-sessions API graduates from proposed to stable, the bespoke webview may be optionally hidden via `agentHarbor.sidebar.surface: "chat-only"` for users who prefer not to maintain two surfaces. Default remains `both`.

### Daemon discovery [status:proposed]

The extension activates on startup (`onStartupFinished`) and:

1. Reads `~/Library/Application Support/agent-harbor/webui.pid` (mac), `~/.local/share/agent-harbor/webui.pid` (Linux), or `%APPDATA%\agent-harbor\webui.pid` (Windows). Format and lifecycle as documented in [Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md#pid-file-and-port-discovery).
2. Verifies the PID is alive and the recorded port answers a health probe.
3. If the daemon is missing, runs `ah webui --background` (the same path the Electron app uses), waits for the PID file to appear, then proceeds.

A status-bar item shows daemon health (`AH ● connected` / `AH ◐ starting` / `AH ✗ disconnected`); clicking it opens a small diagnostics panel.

## Task-to-Workspace Coupling

This is the load-bearing design question. The product requirement is that the
user can launch VS Code, Cursor, Windsurf, or VSCodium however they normally do,
while Agent Harbor still gives them a coherent view of the branch a task is
using. The new conclusion is that VS Code's existing protocol and remote-file
primitives are good enough to solve this without OS-level process retargeting:
Remote-SSH opens whole remote folders read/write, and the extension API's
`FileSystemProvider` is explicitly designed for remote/virtual filesystems with
read, write, directory, delete, rename, create, and watch operations.

Agent Harbor therefore has two supported workspace backends:

1. **Real branch paths** (`file://...`) for full local tool parity. This remains
   the default when the branch is mounted locally, because terminals, debuggers,
   tasks, native file watchers, and disk-path-dependent extensions behave exactly
   as users expect.
2. **BranchFS protocol workspaces** (`agentharborfs://branches/<id>/...`) for local
   or remote branch heads when the current VS Code window is not rooted inside
   that branch, or when the branch should remain virtual. This path is read/write
   for mutable branch heads and read-only for snapshots, base revisions, or
   read-only shares.

OS-level live retarget is superseded. The old Linux `open_tree` / `move_mount`
and Windows `ProcessDeviceMap` work is retained only as historical research and
as code to remove or deprecate; the extension must not make `sandbox-retarget`
part of the normal focus-task flow.

When the M36 decision record says Model B, it is using historical milestone
terminology for live in-window retarget, not the BranchFS protocol workspace
below. macOS does not support Model B because it has no per-process FS-view
primitive for an arbitrary user-launched editor. See the
[M36 decision record](../../milestones/Editor-Support/Editor-Support.milestones.org), the Linux characterization
report [Retarget-Behavior-Linux](../AgentHarborFS/Retarget-Behavior-Linux.md), and
the Windows characterization report
[Retarget-Behavior-Windows](../AgentHarborFS/Retarget-Behavior-Windows.md). The macOS task-focus command does not call daemon live retarget.

### BranchFS provider [status:proposed]

The current implementation registers `agentharborfs` with `isReadonly: true` and
throws `NoPermissions` from `writeFile`, `createDirectory`, `delete`, and
`rename`. The next implementation track turns this into a real BranchFS provider:

- URI shapes:
  - `agentharborfs://branches/<branch-id>/<path>` — mutable branch head, read/write when the caller has write capability.
  - `agentharborfs://snapshots/<snapshot-id>/<path>` — immutable snapshot, read-only.
  - `agentharborfs://branch-bases/<branch-id>/<path>` — immutable base revision for quick diff, read-only.
  - `agentharborfs://shares/<token-id>/<path>` — capability-token view; read/write only when the token grants write.
- Provider methods:
  - `stat`, `readDirectory`, `readFile` keep their current shape but must read from manifest/tree APIs instead of inferring directories only from diffs.
  - `writeFile`, `createDirectory`, `delete`, `rename`, and optional `copy` call new BranchFS REST mutations and surface `FileNotFound`, `FileExists`, `NoPermissions`, and conflict errors as VS Code `FileSystemError`s.
  - `watch` records subscribers and emits `onDidChangeFile` from daemon branch-update events and local provider writes.
- Consistency:
  - `stat`/`readFile` responses carry branch-head snapshot id or ETag metadata.
  - Mutations send `If-Match` / expected-head metadata so a write made against a stale branch head fails with a conflict instead of silently overwriting another editor/agent update.
  - Conflict UI offers _reload remote_, _overwrite_, and _save as new task note/stash_ choices.
- Virtual workspace behavior:
  - `vscode.openFolder(Uri.parse("agentharborfs://branches/<id>/"), { forceNewWindow })` opens a protocol workspace for that branch.
  - `vscode.workspace.updateWorkspaceFolders` can add a BranchFS URI to a multi-root workspace when the user chooses a single-window protocol workflow.
  - The extension declares limited `virtualWorkspaces` support and disables commands that truly require a disk path. It must explain the limitation in the Extensions view.

### Editor-level refresh [status:proposed]

The extension still needs deterministic refresh behavior, but it is now keyed by
branch URI changes and provider events rather than an OS mount swap:

1. **Pause input** to the affected window — display a non-blocking progress item while switching branch focus.
2. **Flush dirty buffers** for the outgoing branch URI/path. The extension iterates `vscode.workspace.textDocuments` and either saves, stashes to the daemon, keeps open, or discards according to `agentHarbor.onSwitchModified`.
3. **Switch focus** by opening/focusing the branch window, adding/focusing a multi-root folder, or replacing the protocol workspace folder with `agentharborfs://branches/<new-id>/`.
4. **Ask the daemon for the change manifest** with `POST /api/v1/sessions/<new-task>/sandbox-diff?from=<old>&to=<new>` when the previous branch is known. BranchFS provider events cover provider-originated writes; the manifest covers branch focus changes and agent-originated updates.
5. **Drive the file explorer and watchers off the manifest/provider events:** emit `onDidChangeFile`, refresh the explorer, and recreate any extension-owned watchers under the old branch URI.
6. **Reload open editors** whose resources changed and close or mark deleted resources.
7. **Synthesize LSP `workspace/didChangeWatchedFiles` notifications** for providers/LSPs that support URI-backed workspaces. For language servers that still require disk paths, surface the virtual-workspace limitation and offer _Open real branch path_ when available.
8. **Refresh Source Control**: the extension's own SCM provider re-fetches the task's modified-files list; built-in Git is invoked only for real `file://` branch folders.

### Models [status:proposed]

Three production workspace models, with immutable preview available in all of them.

#### Model A — Window-per-task / branch (recommended default)

One VS Code window per active task or branch, rooted at the task's branch path. Switching tasks = focusing (or opening) the window for the destination task. This is the default model for users who launch VS Code normally.

Why this is the MVP recommendation:

- **It works identically on all three OSes without any sandbox-launcher or AgentHarborFS-adapter changes.** Each window has a normal `file://` workspace rooted at the branch's real path; the OS does not need to do anything special.
- **Editor-level coordination cost is much lower.** Each window owns its own LSP / watchers / terminal CWD from the start; there is no graceful-refresh sequence to maintain, no edge case where a misbehaving extension keeps a stale FD.
- **The cost** — N tasks ≈ N extension hosts — is real but bounded; users with ≥ 10 simultaneous tasks rarely focus more than 2–3 at a time, and idle windows can be closed without losing daemon state.

This is the recommended default for the MVP and remains the simplest durable model after the MVP.

#### Model B — BranchFS protocol workspace (opt-in)

One VS Code window is rooted at a BranchFS URI such as
`agentharborfs://branches/<branch-id>/`. Selecting a different task replaces or
focuses the protocol workspace folder for that task. No OS namespace or device
map is changed; the branch identity is explicit in the workspace URI.

This is the best single-window model for remote or lazily imported branches
where no local mount exists. It is also useful for local branches when the user
prefers one window and accepts virtual-workspace limitations. It is enabled by
`agentHarbor.workspaceMode: "protocol-branch-workspace"`.

Limitations are surfaced honestly:

- Terminals, debug sessions, build tasks, and extensions that require `Uri.fsPath`
  may be disabled or degraded in a virtual workspace.
- Built-in Git only works against real `file://` folders; Agent Harbor's SCM
  provider supplies branch diff/status for BranchFS workspaces.
- The _Open real branch path_ action is shown whenever the daemon can map the
  BranchFS URI to a mounted local branch path.

The historical `single-window-live-retarget` setting is deprecated. During a
transition release it may be accepted as an alias for
`protocol-branch-workspace` with a warning; after that it should be rejected.

#### Model C — Immutable preview

Enabled in every workspace mode. The same `FileSystemProvider` opens immutable
resources for timeline cards, quick diffs, snapshot inspection, and cautious
cross-task triage:

- `agentharborfs://snapshots/<sid>/<path>`
- `agentharborfs://branch-bases/<bid>/<path>`
- `agentharborfs://branches/<bid>/<path>?readonly=1`

Preview documents show a read-only banner and every mutation method throws
`NoPermissions`. When the user chooses _Edit branch_, the extension opens the
corresponding mutable `agentharborfs://branches/<bid>/...` resource or a real
`file://` branch path.

When the user opens an `agent-harbor://fs/branch/<bid>?host=<host>` OS-level
URL, the extension's [URI handler](#uri-handler) asks the daemon to import the
branch. If the daemon can expose a local mount, full editing opens that mount as
a regular `file://` workspace. Otherwise full editing opens
`agentharborfs://branches/<bid>/` as a BranchFS protocol workspace. Snapshot URLs
always open read-only protocol resources.

#### Model D — Multi-root worktree workspace (opt-in)

AgentHarborFS branches are semantically very close to git worktrees: each is an isolated working directory tree forked from a common base. VS Code shipped first-class git-worktree support in [1.103](https://code.visualstudio.com/updates/v1_103) (built-in `Git: Create / Open / Delete / Migrate Worktree` commands, `git.detectWorktrees` discovery, worktrees rendered as children of the parent repo in the Source Control Repositories view) and the 1.107 "Agent HQ" feature explicitly uses worktrees for background-agent isolation. Model D treats each AgentHarborFS branch the user is actively working on as a **workspace folder in a single multi-root VS Code window**.

Mechanism:

- One VS Code window per user, with a multi-root workspace (`*.code-workspace`). Folder index 0 is a stable "home" placeholder (the user's normal project root, or a synthetic root if none) so first-folder replacement does not restart the extension host.
- When the user picks a task in the sidebar, the extension calls `vscode.workspace.updateWorkspaceFolders(start, deleteCount, ...folders)` to splice the task's branch path into the workspace as a non-first folder named `task-<id> · <title>`. This is a hot operation — no reload, just an `onDidChangeWorkspaceFolders` event ([VS Code multi-root docs](https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces)).
- When the task is dismissed, the same call removes the folder.
- The File Explorer shows N folders, one per active task plus the home placeholder. Built-in Git's worktree detection (`git.detectWorktrees: true`, default) renders each as its own repository in the Source Control Repositories view.
- The sidebar's "focused task" highlights _which_ folder the timeline is bound to but does not constrain the user from opening files in any of them — switching focus is a sidebar-only operation, not a workspace operation.

Pros:

- Single window. Side-by-side comparison of two tasks (split-editor with files from different folders) is trivial.
- Heavy reuse of VS Code's worktree infrastructure: status-bar branch indicator per folder, per-folder Git status, `Git: Compare with Workspace`, `Git: Migrate Worktree Changes…` all work out of the box.
- No sandbox-launcher or AgentHarborFS-adapter changes — works on Linux, macOS, Windows identically.
- Aligns with the two open Microsoft issues asking for exactly this integration — [#311148](https://github.com/microsoft/vscode/issues/311148) (Agents App: multi-root + worktrees + cross-repo tracking) and [#311858](https://github.com/microsoft/vscode/issues/311858) (group terminals/editors/agents per worktree). Neither is claimed by the VS Code team.
- The existing community extension [`git-worktree-manager`](https://github.com/jackiotyu/git-worktree-manager) validates the basic UX — it does the manual version of this for git worktrees and has 250+ stars.

Cons:

- **Per-folder LSP** is the load-bearing weakness. `rust-analyzer` is documented to run one instance per window and largely ignore per-folder settings (tracking issue [rust-analyzer#1104](https://github.com/rust-lang/rust-analyzer/issues/1104) and dependents [#16791](https://github.com/rust-lang/rust-analyzer/issues/16791), [#17086](https://github.com/rust-lang/rust-analyzer/issues/17086), [#17810](https://github.com/rust-lang/rust-analyzer/issues/17810)). `tsserver` shares one server across folders (a community extension exists for the multi-host case). Pylance/pyright handle multi-root cleanly. Practical implication: for Rust-heavy users, Model D works well only when all tasks share a toolchain; cross-toolchain tasks regress in Rust LSP fidelity.
- **Terminal CWD picker**: VS Code prompts "Select working directory for new terminal" when several folders are open. Mitigation: the extension contributes a per-folder `terminal.integrated.cwd` and a "Open Terminal in Focused Task" command (`agentHarbor.openTerminalInFocused`) so the common case is silent.
- **Tasks/launch configs**: per-folder `.vscode/{tasks,launch}.json` works; workspace-level `tasks.json` is restricted to `shell`/`process` types per [docs](https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces). Acceptable for most agent workflows; flagged for users with debugger-heavy setups.
- **Search and find-in-files** span all folders by default. The sidebar provides a _Scope to Focused Task_ toggle that sets `search.searchEditor.defaultNumberOfContextLines` and the search root via `vscode.commands.executeCommand('workbench.action.findInFolder', focusedFolderUri)`.
- **Source Control panel clutter** at 5+ active tasks. The built-in Git extension renders each folder as a separate repository; long-standing issue [microsoft/vscode#251392](https://github.com/microsoft/vscode/issues/251392) requests a flat-mode SCM view for exactly this case. We can ship a small custom view that groups by task in our own SCM provider while the built-in provider stays as a fallback.
- **`vscode.scm` does not let one extension nest multiple `SourceControl` instances under a parent header** — the worktree-as-child rendering in the built-in Git extension is internal. The extension's own per-task SCM groups will sit at top level, ordered by registration. Acceptable; visually distinct from Git's groups.

This is offered as the opt-in `agentHarbor.workspaceMode: "multi-root-worktrees"` — _not_ the MVP default, but the recommended local single-window path for ordinary user-launched VS Code when users actively juggle 3–8 simultaneous tasks. It composes cleanly with Model B for remote branches, Model C for immutable previews, and Model A (right-click a task -> "Open in new window" still available).

#### Model selection: how to choose

| Workspace mode                             | Best for                                                              | Cost                                                                 | Defaults to    |
| ------------------------------------------ | --------------------------------------------------------------------- | -------------------------------------------------------------------- | -------------- |
| `window-per-task` (Model A)                | 1–3 active local tasks, isolation, full terminal/debug/LSP behavior   | N extension hosts; window-switch ceremony                            | MVP default    |
| `protocol-branch-workspace` (Model B)      | Remote/lazily imported branches, one-window virtual editing           | VS Code virtual-workspace restrictions; custom SCM/provider required | Phase 2 opt-in |
| `multi-root-worktrees` (Model D)           | 3–8 active local tasks, side-by-side comparison, native worktree feel | LSP quirks; SCM panel clutter at scale                               | Phase 2 opt-in |
| `single-window-live-retarget` (deprecated) | Historical setting only                                               | Maps to `protocol-branch-workspace` during migration, then removed   | Never          |

Model C immutable preview is enabled in all supported modes.

### Cross-task file open [status:proposed]

When the user is focused on Task A and clicks an `edited` card from Task B in the sidebar:

1. Default (`agentHarbor.openCrossTaskFiles: "preview"`): open the file as an immutable preview, preferably `agentharborfs://branch-bases/<task-B-branch>/<path>` plus the branch-head comparison or `agentharborfs://branches/<task-B-branch>/<path>?readonly=1`, with a banner _"Read-only preview from Task B."_ (Model C.)
2. With `"switch"`: depends on `agentHarbor.workspaceMode`:
   - Under `"window-per-task"` (default): open or focus a window at Task B's branch (Model A).
   - Under `"multi-root-worktrees"`: add/focus Task B's branch folder in the current workspace (Model D) and reveal the file there.
   - Under `"protocol-branch-workspace"`: replace/focus the current BranchFS workspace folder with `agentharborfs://branches/<task-B-branch>/` and reveal the file there.
   - Under deprecated `"single-window-live-retarget"`: behave as `"protocol-branch-workspace"` and show a one-time migration warning.

### What is explicitly out of scope [status:proposed]

- **AgentHarborFS-internal per-process FS view swap.** The [AgentHarborFS Branch-Directory architecture](../AgentHarborFS/Branch-Directory-Architecture.md) deliberately rejects that approach because of VFS-cache pollution. Branches stay distinct real paths; Model C is a read-only virtual preview layer, not a hidden AgentHarborFS path-remapping mechanism.
- **Retroactive retarget of arbitrary running IDEs.** The extension does not inject code into a user-launched VS Code process, move it into a new namespace, or rewrite the meaning of its existing workspace path.
- **AH-launched OS live-retarget mode.** The old Linux/Windows/macOS retarget sketches are historical context only. BranchFS protocol workspaces replace the product need for them.
- **Pretending virtual workspaces are full local workspaces.** VS Code's virtual-workspace model is first-class for browsing/editing provider-backed resources, but some extensions and tools require disk paths. The extension must offer a real branch-path escape hatch when available instead of hiding the limitation.

## Source Control Integration

The extension registers its own `SourceControl` instance per focused task to surface the _agent's_ uncommitted edits as a top-level group in the SCM panel, separately from any committed work the agent has already made:

```
SOURCE CONTROL
  ▾ Agent Harbor: task-B (refactor parser)
      Modified  src/lex/tokenizer.rs    M
      Modified  src/lex/parser.rs       M
      Added     src/lex/peekable.rs     A
  ▾ Git: workspace                       (built-in provider)
      …
```

- The `quickDiffProvider` returns `agentharborfs://<task-branch-base>/<path>` for each resource, which makes VS Code's gutter-diff and _Open Changes_ commands work transparently against the task's base commit.
- The `inputBox` accepts a commit message and, when submitted, calls `POST /api/v1/sessions/<id>/checkpoint` so the agent's working state is checkpointed with a human-authored note. (The agent does not auto-commit; checkpoints are explicit.)
- The built-in Git provider is _not_ disabled; users can still operate on the repository's `.git` directly. The extension's SCM group coexists.

> [status:proposed] **Why a custom SCM provider instead of relying on the built-in Git extension?** Because the AgentHarborFS branch a task runs on may not be a real Git branch (it's a filesystem branch); the agent's work-in-progress lives in the AgentHarborFS overlay until promoted to a Git commit. The custom provider surfaces _what the agent has changed in this task_, which is the metric that matters in the editor.

## Terminal Integration

- **Terminal CWD**: when the user opens a terminal in a window rooted at a task's branch, it inherits the workspace folder as CWD (the branch path). This is automatic — the extension does nothing special.
- **Agent shell**: a contributed command _Agent Harbor: Open Agent Shell_ opens a terminal that targets the agent's pty (so the human can paste commands the agent would see). Routed through `POST /api/v1/sessions/<id>/terminal` (existing endpoint). [status:proposed]

## Configuration

Contributed under the `agentHarbor.*` namespace, surfaced in VS Code's Settings UI:

| Key                                       | Scope   | Default           | Description                                                                                                                                                                                                                                |
| ----------------------------------------- | ------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `agentHarbor.daemonUrl`                   | machine | (auto)            | Override the auto-discovered daemon URL.                                                                                                                                                                                                   |
| `agentHarbor.autoStartDaemon`             | machine | `true`            | Launch `ah webui --background` if not running.                                                                                                                                                                                             |
| `agentHarbor.workspaceMode`               | window  | `window-per-task` | One of `window-per-task` (Model A) \| `protocol-branch-workspace` (Model B) \| `multi-root-worktrees` (Model D). Deprecated value `single-window-live-retarget` is accepted only as a temporary alias for `protocol-branch-workspace`.     |
| `agentHarbor.sidebar.surface`             | machine | `both`            | One of `webview` \| `chat-sessions` \| `both`. `webview` uses only the bespoke sidebar; `chat-sessions` integrates only into Agent HQ via the proposed `chatSessionsProvider` API (Insiders / when stable); `both` ships them in parallel. |
| `agentHarbor.openCrossTaskFiles`          | window  | `preview`         | `preview` \| `switch`. Controls cross-task file-open behaviour.                                                                                                                                                                            |
| `agentHarbor.sidebar.defaultExpanded`     | window  | `true`            | Whether the Active Tasks accordion starts expanded.                                                                                                                                                                                        |
| `agentHarbor.sidebar.activityCardDensity` | window  | `comfortable`     | `compact` \| `comfortable`. Matches the WebUI's density toggle.                                                                                                                                                                            |
| `agentHarbor.voiceInput.mode`             | window  | `disabled`        | `disabled` \| `click-to-talk` \| `hold-to-talk` \| `always-on`.                                                                                                                                                                            |
| `agentHarbor.theme`                       | window  | `follow-editor`   | `follow-editor` \| `light` \| `dark`. Maps to the WebUI's theme tokens.                                                                                                                                                                    |
| `agentHarbor.notifications.inputRequired` | machine | `notification`    | `silent` \| `notification` \| `modal`.                                                                                                                                                                                                     |

[status:proposed] All settings persist via VS Code's standard configuration store. Per-task overrides are stored in workspace state.

## Commands & Keybindings

Contributed commands (default keybindings; all rebindable):

| Command                           | Default                                   | Action                                                                       |
| --------------------------------- | ----------------------------------------- | ---------------------------------------------------------------------------- |
| `agentHarbor.newTask`             | `Ctrl/Cmd+Shift+T`                        | Open task entry in the sidebar.                                              |
| `agentHarbor.focusSidebar`        | `Ctrl/Cmd+Shift+A`                        | Reveal the Agent Harbor sidebar.                                             |
| `agentHarbor.switchTask`          | `Ctrl/Cmd+Shift+Tab`                      | Open a quick-pick of active tasks (focus in current window).                 |
| `agentHarbor.openTaskInNewWindow` | `Ctrl/Cmd+Shift+N` (when sidebar focused) | Quick-pick of active tasks, opens the selected task in a new VS Code window. |
| `agentHarbor.replyToFocusedTask`  | `Ctrl/Cmd+Shift+R`                        | Move focus to the reply input.                                               |
| `agentHarbor.openInWebUI`         | (none)                                    | Open the focused task in the browser WebUI.                                  |
| `agentHarbor.openAgentShell`      | (none)                                    | Open a terminal targeting the focused session's pty.                         |
| `agentHarbor.daemon.restart`      | (none)                                    | Stop and re-launch the daemon.                                               |
| `agentHarbor.daemon.showLogs`     | (none)                                    | Open daemon logs in an output channel.                                       |
| `agentHarbor.chatSessions.resume` | (none)                                    | Resume a stopped or interrupted task's session (chat-session item menu).     |

## URI Handler

The extension registers a `vscode://` URI handler for the path `agent-harbor.agent-harbor/open`. The `agent-harbor://` OS-level handler ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md)) translates `agent-harbor://task/<id>` and `agent-harbor://fs/branch/<bid>` URLs to `vscode://agent-harbor.agent-harbor/open?...`. The extension handles:

- `?task=<id>` — focus or open a window for the task.
- `?branch=<bid>[&host=<host>][&token=<t>]` — ask the daemon to import the branch (per [Cross-Machine Branch Sharing](../AgentHarborFS/Cross-Machine-Branch-Sharing.md)), then either open a window at the resulting local mount path or open the requested file as an `agentharborfs:` preview.
- `?snapshot=<sid>[&host=<host>][&token=<t>]` — same, for a snapshot. Snapshots open through read-only preview by default; the user may also open the materialized local mount as read-only workspace content when supported.
- `?path=<path>` (combined with any of the above) — reveal/open that specific path within the branch/snapshot.

On receipt, the extension:

1. Ensures the daemon is reachable.
2. For `task=`, looks up the task and finds its branch path. For `branch=` / `snapshot=`, asks the daemon to import the identifier (locally-known or cross-machine, per the URL's `host`/`token`) and waits for a local mount path. The webview shows a _Fetching branch…_ placeholder during the import.
3. Focuses (or opens) a branch-rooted window/workspace folder when the user wants full editing, or opens `path=` through the `agentharborfs:` provider when the current instance is only previewing the branch/snapshot.

## Performance and Reliability

- **Cold-start budget**: under 300 ms from VS Code "ready" event to sidebar webview ready (first paint), excluding daemon health probe. The webview bundle is < 250 KB gzipped (SolidJS plus shared components). [status:proposed]
- **SSE reconnection**: the shared SSE client already handles exponential backoff. The extension surfaces disconnected state via the status-bar item; the timeline shows a non-modal banner "Reconnecting…" when the stream drops. [status:proposed]
- **Daemon failures**: if `ah webui` exits unexpectedly, the extension auto-restarts it once. On the second failure within 60 s, it stops auto-restarting and shows an actionable error toast with _View Logs_ and _Restart_ buttons. [status:proposed]
- **Webview crash recovery**: webview state is rehydrated from `vscode.setState`/`getState` on reload — the focused-task id and accordion scroll position survive. [status:proposed]

## Telemetry and Privacy

The extension emits no telemetry of its own. It optionally forwards usage events to the daemon (which already has a configured telemetry policy via the user's Agent Harbor settings). Turning off telemetry in `ah` turns it off in the extension. [status:proposed]

## Testing Strategy

Three layers, mapping onto the structure documented in the [Editor Support testing architecture](Editor-Support.md#testing-architecture):

### Layer 1 — Headless ViewModel tests [status:proposed]

Every ViewModel — both the shared ones from `webui/shared/viewmodel/` and the VS-Code-specific ones from `ide-plugins/vscode/src/viewmodel/` — is unit-tested with **Vitest** without a VS Code host. Inputs are stubbed REST/SSE event streams plus stubbed `vscode` API surfaces (only the small subset the ViewModel touches: `Memento`, `WorkspaceFolder`, `Disposable`); outputs are the ViewModel's reactive signals.

Coverage target ≥ 90 % of branches in:

- The shared `ActivityTimelineVM`, `ModifiedFilesVM`, `DraftCardVM`, `SessionListVM`, `BranchFocusVM`, `ReplyInputVM`, `FocusedTaskVM`.
- The VS-Code-specific `WorkspaceFoldersVM` (Model D folder splicing + per-folder SCM grouping), `BranchFsWorkspaceVM` (provider URI focus, write conflicts, virtual-workspace capability warnings), `SidebarSurfaceVM` (webview vs `chatSessionsProvider` dispatch), and `UriRouteVM` (`agent-harbor://...` URL parsing and dispatch).

This layer ships with the same `just ide-test-shared` target the rest of the project uses; it is the fastest feedback loop and where the bulk of test code lives.

### Layer 2 — Host-driven end-to-end tests via WDIO [status:proposed]

The MVP test framework for layer 2 is **[WDIO (WebdriverIO)](https://webdriver.io/)** with the **[`wdio-vscode-service`](https://www.npmjs.com/package/wdio-vscode-service)** plugin (v6+) and Mocha as the test runner. WDIO drives a real VS Code Insiders binary via chromedriver and exposes a `Workbench` page object plus a stable API for inspecting webviews — including the **nested-iframe webview content** that other VS Code testing approaches (`@vscode/test-electron` / the official Extension Test Runner) cannot peek into. This is the load-bearing capability for our extension: the sidebar is a webview with a SolidJS app whose state is what tests need to assert against. Direct DOM access to the SolidJS components inside the webview is non-negotiable.

**Test stack** (mirrors the structure proven on a previous in-house VS Code extension):

```
test/wdio/
├── wdio.conf.ts              # WDIO config: chromedriver, vscode-insiders, capabilities
├── tsconfig.wdio.json         # Separate tsconfig with Node16 + DOM libs
├── helpers/
│   ├── daemon-fixture.ts      # Spawns webui/mock-server and tears it down
│   ├── workspace-fixture.ts   # Prepares a temp workspace + AgentHarborFS-style branch dirs
│   └── diagnostics.ts         # Captures screenshots, extension-host logs, webview HTML on test failure
├── page-objects/
│   ├── index.ts
│   ├── extension-state.ts     # ExtensionState — ensureActivated, isActive, waitForCommands
│   ├── sidebar.ts             # SidebarPanel — header, accordion, focused-task header, timeline
│   ├── timeline.ts            # ActivityTimeline — card list, filtering, expand/collapse, auto-follow
│   ├── task-entry.ts          # TaskEntryPanel — fill form, submit, observe transitions
│   ├── reply-input.ts         # ReplyInput — text + voice
│   ├── workspace-folders.ts   # WorkspaceFolders — current state for Model D assertions
│   ├── scm.ts                 # SourceControlPanel — agent-harbor's per-task SCM groups
│   ├── changes-panel.ts       # For Agent HQ integration's right-hand panel
│   └── webview-inspect.ts     # Nested-iframe navigation helpers (switchToFrame chain)
├── specs/
│   ├── smoke/                 # Activation, commands registered, sidebar mounts
│   │   ├── activation.e2e.ts
│   │   ├── daemon-discovery.e2e.ts
│   │   └── sidebar-mount.e2e.ts
│   ├── ui/                    # Sidebar UX flows against the mock daemon
│   │   ├── task-list.e2e.ts
│   │   ├── timeline-streaming.e2e.ts
│   │   ├── new-task.e2e.ts
│   │   └── reply-flow.e2e.ts
│   ├── workspace/             # Model A / B / D selection and behaviour
│   │   ├── window-per-task.e2e.ts
│   │   ├── multi-root.e2e.ts
│   │   └── protocol-branch-workspace.e2e.ts
│   ├── scm/                   # SCM provider + QuickDiffProvider
│   │   └── per-task-scm.e2e.ts
│   ├── uri/                   # URI handler — task URLs and agent-harbor://fs/...
│   │   └── uri-handler.e2e.ts
│   └── deep/                  # Slow, full-flow scenarios (cross-task preview, etc.)
│       ├── cross-task-preview.e2e.ts
│       └── branchfs-write-roundtrip.e2e.ts
```

#### Why WDIO over alternatives

The official [`@vscode/test-electron`](https://github.com/microsoft/vscode-test) + the in-process test runner is the path Microsoft documents and is fine for command-level testing. It cannot, however, drill into the **webview's** DOM — webviews are nested in two-to-three levels of `<iframe>` elements and the extension-host context the official runner provides cannot reach across that boundary. Our sidebar is the entire user-facing surface; we need to assert on what users see _inside_ the webview, including arbitrary SolidJS-rendered state.

WDIO + `wdio-vscode-service` drives VS Code through chromedriver — the same protocol that drives Chrome for ordinary web testing. That gives us:

- `browser.switchToFrame(iframeElement)` to step into the webview's first-level iframe, then the inner `<iframe>` the webview API generates around user content, then optionally the sandbox iframe — typically two or three hops to reach the SolidJS root.
- Standard WebDriver primitives (`$('[data-task-row]')`, `.click()`, `.getText()`, `.waitForExist()`) once we're inside.
- Visual regression hooks (per-page-object screenshot snapshots saved under `test/wdio/__snapshots__/` for diff-friendly review).

Playwright with `_electron.launch` is also viable for the outer shell but does not handle the deeply-nested webview iframes as cleanly as WDIO's `switchToFrame` chain. The previous in-house extension explicitly converged on WDIO after starting with Playwright; we adopt that learning here.

#### Page-object pattern

Each test interacts with page objects, never with raw selectors. A page object is a thin TypeScript class that:

- Owns the selectors and the iframe navigation chain for its surface.
- Exposes verbs in the language of the feature (`sidebar.openNewTaskForm()`, `taskRow('task-B').focus()`, `timeline.waitForCard({ kind: 'edited', path: 'src/lex/parser.rs' })`).
- Has a `state()` method that returns a structured snapshot of the rendered surface (used as both a debugging aid and a snapshot target).

Example outline:

```ts
class SidebarPanel {
  async newTaskButton(): Promise<WebdriverIO.Element> {
    /* navigate iframes, return element */
  }
  async accordion(): Promise<ActiveTasksAccordion> {
    /* returns nested page object */
  }
  async focusedTask(): Promise<FocusedTaskHeader | null>;
  async timeline(): Promise<ActivityTimeline>;
  async surfaceMode(): Promise<'webview' | 'chat-sessions' | 'both'>;
}

class ActiveTasksAccordion {
  async isExpanded(): Promise<boolean>;
  async taskCount(): Promise<number>;
  async tasks(): Promise<TaskRow[]>;
  async filter(text: string): Promise<void>;
  async expand(): Promise<void>;
  async collapse(): Promise<void>;
}

class TaskRow {
  constructor(
    private el: WebdriverIO.Element,
    public id: string,
  ) {}
  async status(): Promise<TaskStatus>;
  async title(): Promise<string>;
  async focus(): Promise<void>;
  async openInNewWindow(): Promise<void>;
  async openInNewWorkspaceFolder(): Promise<void>; // Model D
}

class ActivityTimeline {
  async cards(): Promise<ActivityCardSnapshot[]>;
  async waitForCard(
    matcher: Partial<ActivityCardSnapshot>,
    timeout?: number,
  ): Promise<ActivityCardSnapshot>;
  async expand(cardId: string): Promise<void>;
  async toggleAutoFollow(): Promise<void>;
}
```

Tests read top-to-bottom in the language of the feature:

```ts
it('new task appears in the accordion and streams events', async () => {
  const sidebar = await SidebarPanel.open();
  await sidebar.newTaskButton().click();
  const entry = await sidebar.taskEntryPanel();
  await entry.fill({ prompt: 'Refactor parser', repository: 'demo-repo' });
  await entry.submit();
  await sidebar.accordion().waitForTaskCount(1);
  const row = (await sidebar.accordion().tasks())[0];
  await row.focus();
  await sidebar.timeline().waitForCard({ kind: 'thought' });
});
```

#### Daemon backing — two modes

Layer-2 tests run in one of two backing modes, chosen per spec file:

- **`webui-mock-server` mode** (fast, used by `specs/smoke/*`): the existing [`webui/mock-server/`](../../webui/mock-server/) is spawned by a WDIO before-all fixture. Suitable for verifying activation, command registration, and "the sidebar mounts and renders three hard-coded tasks" — i.e. tests where the daemon contract is the _only_ thing being exercised and the test does not need realistic agent activity.
- **Scenario-driven mode** (canonical for `specs/ui/*`, `specs/workspace/*`, `specs/scm/*`, `specs/uri/*`, `specs/deep/*`): mirrors the [Editor Support testing architecture](Editor-Support.md#layer-2--scenario-driven-host-integration-tests-statusproposed) and the project's [Unified E2E pattern](../../tests/unified-e2e/Unified-E2E-Test-Design.md). The before-all fixture spawns a **real `ah webui` daemon** plus a **real `LlmMockServer`** loaded with a [scenario YAML](../Scenario-Format.md) file from the shared `tests/ide-e2e/scenarios/` library, plus optional fleet executors. The test posts one kick-off prompt via `POST /api/v1/tasks`, then drives the editor and asserts on the rendered surface. All agent activity the sidebar consumes is the result of real production code reacting to the scripted LLM responses.

The scenario YAML library is **shared across the VS Code, Emacs, and Vim test suites**. Adding a scenario benefits every editor; the WDIO suite consumes it via a small TypeScript wrapper around the same Rust harness the Vim/Emacs suites use (the wrapper spawns the harness as a subprocess and reads the daemon endpoint back over JSON-RPC).

Scenario test outline (TypeScript, WDIO + Mocha):

```ts
import { scenarioTest } from '../../helpers/scenario-harness';
import { SidebarPanel, ActivityTimeline } from '../../page-objects';

scenarioTest(
  'scenarios/feedback-request-immediate-response.yaml',
  'sidebar renders feedback request and user response',
  async ({ harness }) => {
    const sidebar = await SidebarPanel.open();
    await sidebar.accordion().waitForTaskCount(1);
    const focused = await sidebar
      .accordion()
      .tasks()
      .then(t => t[0]);
    await focused.focus();

    const timeline = sidebar.timeline();
    await timeline.waitForCard({ kind: 'feedback-request' }, 10_000);

    const reply = await sidebar.replyInput();
    await reply.type('yes, ship it');
    await reply.submit();

    await timeline.waitForCard({ kind: 'completed' }, 10_000);

    await sidebar.takeScreenshot('feedback-flow-complete');
  },
);
```

The `scenarioTest` helper wraps Mocha's `it()`, sets up `before/after` hooks that spawn the harness, and exposes the harness handle (with the daemon URL, mock LLM URL, and workspace path) to the test body.

#### Diagnostics

On test failure, the WDIO test wrapper captures:

- Full-window screenshot (`test/wdio/__diagnostics__/<test-name>.png`).
- Webview HTML (after navigating all three iframe hops).
- The browser console log.
- The extension host's output channel as observed via VS Code's `vscode.window.activeTextEditor` after a _Show Output Channel_ command.
- The mock daemon's request log.

This is what the previous in-house extension converged on after hard-to-debug flake hunts; we adopt it from day one.

#### CI integration

- `just ide-test-vscode-smoke` runs `specs/smoke/*` on every PR. Target wall-clock: under 90 s.
- `just ide-test-vscode-ui` runs `specs/{ui,workspace,scm,uri}/*` on every PR. Target wall-clock: under 8 min.
- `just ide-test-vscode-deep` runs `specs/deep/*` nightly and on release-branch PRs. Untimed.
- Tests run against VS Code Insiders pinned to a known-good build (`VSCODE_INSIDERS_PATH` env var); the `wdio.conf.ts` falls back to `browserVersion: 'insiders'` if the env var is unset, downloading the binary on demand.

### Layer 3 — End-to-end against the real daemon [status:proposed]

A small number of nightly scenarios run the same Layer-2 specs against a real `ah webui --background` instance with a real AgentHarborFS branch, verifying that the wire protocol matches what the extension expects. Same WDIO suite, different fixture.

### Daemon contract tests

The REST and SSE contract is verified by the existing `js-libs/rest-client/` and `webui/e2e-tests/` test matrix; the VS Code extension consumes those packages directly and inherits the contract guarantees, with no separate set of contract tests.

### What's intentionally not done in Layer 2

- We do not test the SolidJS components themselves at layer 2 — those are tested in the WebUI's Vitest+JSDOM unit suite as ordinary components. Layer 2 asserts on _rendered behaviour at the editor surface_ (text content, click handlers wired correctly, command-palette commands appearing) — not on internal component state.
- We do not test the Agent HQ `chatSessionsProvider` integration in CI until the API graduates from proposed to stable (since the test runner would need to track API drift). A short manual-test checklist covers it during the proposed window; once stable, dedicated WDIO specs land alongside `specs/ui/`.

## Packaging and Distribution

- **MVP**: side-loaded `.vsix` published from the repository's release pipeline. Installable via `code --install-extension agent-harbor-x.y.z.vsix`. [status:proposed]
- **Phase 2**: marketplace publication (VS Code Marketplace + Open VSX) once the extension is stable. [status:proposed]
- **Bundled with `ah`**: the `ah` CLI gains a subcommand `ah editor install vscode` that downloads/installs the matching `.vsix`. Matched by `ah editor uninstall` and `ah editor doctor`. [status:proposed]

## Compatibility

- **VS Code**: minimum engine `^1.95.0` (December 2024). Required for `WebviewView.retainContextWhenHidden` in stable and the modernized TreeView APIs. Localization (`vscode.l10n`, available since VS Code 1.73) sets no higher floor; the extension's localization is specified in [Localization.md § VS Code extension](../Localization.md#vs-code-extension). [status:proposed]
- **VSCodium, Cursor, Windsurf**: tested as a target list. The extension uses no Microsoft-proprietary APIs (Copilot Chat APIs, etc.). [status:proposed]
- **OS**: macOS 13+, Linux (glibc 2.31+), Windows 10/11. Aligned with the rest of agent-harbor.

## Milestones (initial)

| #   | Milestone                                                                                   | Notes                                                                                                                                                                                                                                                       |
| --- | ------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Extract `webui/shared/` — ViewModels, services, pure components.                            | Prerequisite. Must land before #3.                                                                                                                                                                                                                          |
| 2   | Extension scaffold (extension host, webview boundary, daemon discovery, status bar, no UI). | Standalone deliverable.                                                                                                                                                                                                                                     |
| 3   | Sidebar UI — header, accordion, focused-task header, timeline. Read-only.                   | Consumes shared package.                                                                                                                                                                                                                                    |
| 4   | Task entry inline panel.                                                                    | Implements `<DraftTaskCard>` consumption.                                                                                                                                                                                                                   |
| 5   | Reply input + voice input.                                                                  | Optional voice input under a setting.                                                                                                                                                                                                                       |
| 6   | Window-per-task workflow (Model A).                                                         | Cross-window focus broker via daemon.                                                                                                                                                                                                                       |
| 7   | `agentharborfs:` FileSystemProvider for immutable preview (Model C).                        | Requires daemon endpoint `GET /branches/<id>/files/<path>` and snapshot/base URI support.                                                                                                                                                                   |
| 8   | Source Control provider with `QuickDiffProvider`.                                           | Requires Model C.                                                                                                                                                                                                                                           |
| 9   | URI handler for `ah://task/...` and `agent-harbor://fs/...`.                                | Round-tripped with the OS-level `agent-harbor://` handler.                                                                                                                                                                                                  |
| 10  | Multi-root worktree workspace (Model D).                                                    | Uses `vscode.workspace.updateWorkspaceFolders`; integrates with the built-in Git extension's worktree commands; contributes a "Scope to Focused Task" search action and `terminal.integrated.cwd` per folder to suppress the CWD picker in the common case. |
| 11  | `chatSessionsProvider` integration.                                                         | Publishes tasks as chat sessions in Agent HQ; renders activity timeline as chat-session content; surfaces changed files in the Changes panel. Available on Insiders first; stable when the API graduates.                                                   |
| 12  | Read/write BranchFS REST + VS Code provider.                                                | Implement `writeFile`, `createDirectory`, `delete`, `rename`, provider watch events, per-URI read-only enforcement, ETag/expected-head conflict handling, and WDIO write/delete/rename coverage.                                                            |
| 13  | BranchFS protocol workspace focus (Model B).                                                | `agentHarbor.workspaceMode = "protocol-branch-workspace"` opens/focuses `agentharborfs://branches/<id>/` folders for local or remote branch heads; deprecated `single-window-live-retarget` aliases here during migration.                                  |
| 14  | Marketplace + Open VSX publishing.                                                          | Phase 2.                                                                                                                                                                                                                                                    |

Detailed sequencing belongs in a separate `.milestones.org` file once this PRD is approved.

## Risks

| Risk                                                                                                        | Likelihood    | Impact           | Mitigation                                                                                                                                                                                                                           |
| ----------------------------------------------------------------------------------------------------------- | ------------- | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Extracting `webui/shared/` is harder than expected because of SolidStart-only modules in shared components. | Medium        | High (blocks #3) | Audit early; carve out a SolidStart-free sub-tree before starting the extension.                                                                                                                                                     |
| Webview bundle size grows past the 250 KB budget.                                                           | Medium        | Medium           | Code-split per route within the webview; lazy-load the task-entry form.                                                                                                                                                              |
| Window-per-task UX feels heavyweight to users running ≥3 simultaneous tasks.                                | Medium        | Medium           | Ship Model D for mounted local branches and Model B BranchFS protocol workspaces for remote/virtual branches; keep Model A as the full-fidelity default.                                                                             |
| Model D's per-folder LSP behaviour degrades for rust-analyzer users with cross-toolchain tasks.             | Confirmed gap | Medium           | Document the limitation; recommend Model A for full per-branch LSP isolation, Model B only for workflows that tolerate virtual-workspace limits; track [rust-analyzer#1104](https://github.com/rust-lang/rust-analyzer/issues/1104). |
| The `chatSessionsProvider` API is proposed-only at extension time; ships on Insiders before stable.         | Medium        | Low              | Default `agentHarbor.sidebar.surface = "webview"` until the API graduates; `both` becomes the default once stable. The bespoke webview is always available as a fallback.                                                            |
| BranchFS provider writes race with agent/editor writes to the same branch.                                  | Medium        | High             | Require expected-head/ETag writes, return conflicts, and test reload/overwrite/stash flows.                                                                                                                                          |
| BranchFS protocol workspace lacks full terminal/debug/LSP parity.                                           | Medium        | Medium           | Surface VS Code virtual-workspace limitations, disable disk-path-only commands, and offer _Open real branch path_ whenever a local mount exists.                                                                                     |
| `vscode.git` extension API breaks across Cursor/Windsurf forks.                                             | Low           | Medium           | Feature-detect; fall back to shelling out to `git`.                                                                                                                                                                                  |
| Daemon does not yet expose mutating BranchFS endpoints — required for read/write protocol workspaces.       | Confirmed gap | High             | Add write/mkdir/delete/rename endpoints, generated client helpers, OpenAPI coverage, and E2E provider tests before enabling Model B.                                                                                                 |
| Some third-party language servers behave badly under multi-root mode.                                       | Medium        | Low              | Document; default to window-per-task.                                                                                                                                                                                                |

## Open Questions

1. [status:open] Should `webui/shared/` extraction land before, alongside, or after the extension MVP? Landing it before is cleanest but slows time-to-first-demo.
2. [status:open] What exact REST mutation shape should BranchFS use? Current proposal: `PUT /branches/<id>/files/<path>`, `DELETE /branches/<id>/files/<path>`, `POST /branches/<id>/directories/<path>`, and `POST /branches/<id>/moves`, all with expected-head conflict guards.
3. [status:open] Remote-cluster support: should the extension's daemon discovery support a remote `ah webui` over HTTPS, or do we ship a separate "remote" mode? Probably the latter, paired with the existing [Remote-Mode](../Remote-Mode.md) spec.
4. [status:open] Which BranchFS URI should the QuickDiff provider use for uncommitted task changes: immutable base snapshot id or a stable `branch-bases/<bid>` alias that tracks branch metadata?
5. [status:open] In Model A (window-per-task), how does cross-window focus work on Linux/Wayland where window activation is restricted? Likely needs a daemon-side notification ("user wants focus") plus an in-extension toast in the target window with a _Focus_ button as a fallback.
6. [status:open] Should the extension auto-pin the focused task to the user's OS taskbar / Dock badge (via VS Code's badge API or a fallback) when input is required? Or only via VS Code notifications?
7. [status:open] How is theme parity maintained between the webview (CSS variables: `var(--vscode-editor-background)`) and the WebUI (Tailwind tokens)? Most likely answer: the WebUI shared package exposes a token mapping consumed via CSS variables, and the extension provides a thin VS Code -> WebUI token bridge.
8. [status:open] In Model D, when a task is removed from the workspace (the user closes a folder), should its activity-timeline subscription be torn down or kept alive? Keep-alive matches the "ambient awareness" model the WebUI dashboard uses (you see N tasks running even when you're not focused on them); tear-down matches the workspace-folder semantic. Probably keep-alive at the daemon level, tear down the UI binding when the folder is removed — but worth user testing.
9. [status:open] Model D's per-folder SCM panel becomes cluttered at 5+ active tasks. Track [microsoft/vscode#251392](https://github.com/microsoft/vscode/issues/251392) (flat-mode SCM) for an upstream fix. In the meantime, should we ship a "compact SCM" custom view that groups our per-task SCM providers into a single tree? Probably yes for Model D users.
10. [status:open] Should agent-harbor file feature requests / contribute PRs to microsoft/vscode for [#311148](https://github.com/microsoft/vscode/issues/311148) (multi-root + worktrees in Agents App) and [#311858](https://github.com/microsoft/vscode/issues/311858) (group terminals/editors/agents per worktree)? Both are unclaimed by Microsoft and both reduce the work we'd have to do in Model D. Worth weighing engineering investment vs in-extension workarounds.
