---
title: VS Code Extension — Product Requirements and UI Specification
status: proposed
last_updated: 2026-05-11
---

# VS Code Extension PRD

## Summary

A VS Code extension that surfaces Agent Harbor's task management and live agent-activity views inside the editor, packaged so the **same SolidJS components and ViewModels that render those views in the [WebUI](../WebUI-PRD.md) are reused inside a docked sidebar**. The sidebar looks and behaves like the GitHub Copilot Chat sidebar but is wired to the local `ah webui` daemon. Selecting an active task in the sidebar brings the rest of the editor (file explorer, open buffers, git, terminal, search) onto that task's AgentFS branch.

The extension targets stock VS Code, VSCodium, Cursor, and Windsurf — anything that loads VS Code extensions and ships a recent enough API. The build artifact is a single `.vsix`.

## Goals

- Engineers monitoring or steering agent work never have to leave VS Code to do the routine operations they would otherwise do in the WebUI. [status:proposed]
- A single source of truth for the activity-timeline UI: the SolidJS components live in `webui/app/src/components/task-details/`, and both the WebUI and the extension consume them. [status:proposed]
- A single source of truth for the data model: both clients consume `@agent-harbor/rest-client` and `@agent-harbor/sse-client` from [`js-libs/`](../../../js-libs/). [status:proposed]
- Switching the focused task transparently flips the rest of the editor onto that task's filesystem branch, including git/SCM state. [status:proposed]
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
- [AgentFS Branch-Directory Architecture](../AgentFS/Branch-Directory-Architecture.md) — the filesystem model behind task-to-workspace coupling.
- [AgentFS Per-process FS Mounts](../AgentFS/AgentFS-Per-process-FS-mounts.md) — explicit on what AgentFS does _not_ support, which constrains the design below.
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
4. **Inspect changed files on the task's branch.** Select a task → the editor's Source Control panel shows the modified files on that task's AgentFS branch; clicking a file opens VS Code's built-in diff against the task's base. [status:proposed]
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
│   ● task-C · Bench: agentfs throughput      │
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
  - **Row actions** on hover (and via keyboard menu): _Focus this task_ (default on click; switches the current window per `workspaceMode`), _Open in new window_ (`vscode.openFolder(branchUri, { forceNewWindow: true })` — always available regardless of `workspaceMode`), _Open in WebUI_, _Stop / pause_. The "Open in new window" action is the recommended way to keep a side-by-side view of two tasks even when Model B (live retarget) is enabled.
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

Pinned to the bottom of the sidebar when the focused task is in a state that accepts user replies (`needs input`, `feedback requested`, or `running` with no blocking question). Multiline, with `Cmd/Ctrl+Enter` to submit. Same voice-input modes the WebUI Input Required Modal supports (click-to-talk, hold-to-talk, always-on) — implemented via the webview's `getUserMedia` plus a streaming transcription call back to the daemon. [status:proposed]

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
│  Runtime       [ local-agentfs            ▾]│
│  Delivery      [ pull-request             ▾]│
│                                              │
│  [ Save Draft ]              [ Start Task ] │
└─────────────────────────────────────────────┘
```

The form is the same `<DraftTaskCard>` SolidJS component from the WebUI's task feed, with two differences: [status:proposed]

1. The _Repository_ dropdown defaults to the repository hosting the currently open VS Code workspace (if any), discovered via `vscode.git`'s API or `git rev-parse`.
2. The form supports an "open in this window" toggle. When on (default for users in a single-window workflow), submitting the task will, after the daemon creates the AgentFS branch, open that branch in the current window (see [Task-to-Workspace Coupling](#task-to-workspace-coupling)); when off, the task is created but the window stays put.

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

The repository will grow a new package `webui/shared/` (already scaffolded — see [webui/shared/](../../../webui/shared/)) that exports:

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

- **Task** → `ChatSessionItem` with `id` = task id, `label` = task title, `status` mapped from the WebUI's task-status enum.
- **Session within a task** → either a sub-`ChatSessionItem` or surfaced via the stream picker; the API does not yet model sub-sessions cleanly, so multi-agent tasks initially expose only the primary session here.
- **Activity timeline** → `registerChatSessionContentProvider` returning a `ChatSession` whose history we synthesize from the SSE event stream (thought/ran/edited/read/completed mapped onto chat-style messages with rich content blocks).
- **Changed files** → `ChatSessionChangedFile[]` updated from the modified-files stream the WebUI already tracks.
- **New task picker** → `ChatSessionItemController.newSessionMenuActions` mapped onto agent-harbor's task-entry flow.

What the chat-sessions API **does not** give us (and what we therefore keep in the bespoke webview):

- A first-class link between a `ChatSessionItem` and a workspace folder / worktree. Triggering Model D (multi-root) is via a context-menu command on the session, not a capability flag on the API. Same for Model A's "open in new window" and Model B's "live retarget."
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

This is the load-bearing design question. It splits into two independent sub-questions: (1) at the **OS level**, can the path the editor process sees at `/workspace` be transparently retargeted to a different AgentFS branch without restarting the editor? (2) at the **editor level**, what does VS Code (open buffers, file watchers, language servers, source control) do in response? The first has clean per-platform answers; the second is the same shape of work on every platform.

### OS-level retargeting feasibility [status:proposed]

Agent Harbor exposes each task's filesystem branch at a distinct real path under the AgentFS mount (`/mnt/agentfs/branches/<id>/` on Linux, `/Volumes/AgentFS/branches/<id>/` on macOS, `\Device\AgentFS-<id>\branches\<id>\` under Windows). The editor process is launched inside the agent-harbor sandbox with a single path — call it `/workspace` — that bind-mounts (or symlinks) to one of those branch directories. The question is whether the daemon can swap that bind/symlink under a running editor without killing it.

#### Linux — feasible, no sandbox-launcher changes required

The existing Linux sandbox launcher ([Sandboxing/Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md) §16) already does `unshare(CLONE_NEWNS)` and `mount --make-private /` before any bind mounts, which is the only precondition the kernel requires for safe external manipulation. From outside the editor's namespace, the agent-harbor daemon (holding `CAP_SYS_ADMIN` in the target user namespace) retargets `/workspace` via the modern Linux mount API:

1. `int detached = open_tree(AT_FDCWD, "/mnt/agentfs/branches/<new-id>", OPEN_TREE_CLONE)` — produces a detached clone of the new branch mount, in the daemon's own namespace.
2. `setns(pidfd_of_editor, CLONE_NEWUSER | CLONE_NEWNS)` — briefly attach the calling thread to the editor's namespace.
3. `move_mount(detached, "", AT_FDCWD, "/workspace", MOVE_MOUNT_F_EMPTY_PATH)` — stack the new mount over `/workspace`.
4. `umount2("/workspace", MNT_DETACH)` _once_ — peel off the old mount, leaving the new one on top.

The legacy `nsenter -t <pid> -U -m -- mount --bind ...` works on older kernels but the new API is preferred (runc/crun use it). See [setns(2)](https://man7.org/linux/man-pages/man2/setns.2.html), [mount_namespaces(7)](https://man7.org/linux/man-pages/man7/mount_namespaces.7.html), and Christian Brauner’s [Mounting into mount namespaces](https://people.kernel.org/brauner/mounting-into-mount-namespaces).

Caveats — these are editor-level, not kernel-level (covered in the _Editor-level coordination_ section below):

- Open FDs the editor holds against files inside the old branch keep referencing the old inodes — `read()`/`write()` on those FDs continue to hit the old branch. Most importantly, **dirty buffers flushed _after_ the swap save to the old branch's files unless the editor closes the FDs first.**
- `inotify` watches are inode-keyed; they keep firing for old-branch events and never fire for the new branch until re-armed.
- Dentry cache is mount-relative — no stale-cache hazard for _new_ opens, which resolve correctly through the new mount.

#### macOS — feasible via mount-swap inside the chroot; small AgentFS adapter change required

macOS has no mount namespaces, no per-process device map, no usable `mount --bind` (XNU's `mount_nullfs` is gated behind an Apple-private entitlement), and `chroot(2)` is per-process — a parent's later `chroot()` does not propagate to children that have already forked. `sandbox_init` profiles are monotonic and cannot be replaced from outside. Endpoint Security is observe-and-authorize, not redirect-capable.

So the macOS retarget cannot work by changing the editor's chroot. Instead it works by **swapping the mount underneath the editor's chroot at a fixed sub-path**:

1. At sandbox launch the macOS sandbox launcher chroots the editor at a _wrapper_ directory like `/var/sandbox/<sid>/root/` (not at the FSKit volume itself). Inside the wrapper, `/workspace` is a mountpoint where the active branch's FSKit volume is mounted.
2. To retarget, the daemon either:
   - **(2a) Asks the AgentFS FSKit extension to rebind its current-branch view via XPC.** The mountpoint stays the same; the extension swaps which branch's contents it serves. Pre-existing vnodes remain valid (the FSKit framework keeps them alive), and new path lookups resolve through the new branch. This is the cleanest path — no unmount, no `MNT_FORCE` vnode-reclaim trap — but requires the [AgentFS FSKit adapter](../AgentFS/AgentFS-FsKit-Adapter.md) to gain a daemon-controllable "current branch" attribute on the volume.
   - **(2b) Unmounts and re-mounts** with a different branch's FSKit volume at the same path. Cleaner architecturally (each branch is its own volume) but requires multiple `FSResource` instances in the FSKit adapter, because macOS 15 ties one extension to one volume by default. Open FDs on the old mount become permanently broken (`MNT_FORCE` semantics: XNU sends vnodes through `VOP_RECLAIM` into the "dead" filesystem and existing FDs are _not_ rewired to whatever mounts next). This is acceptable because the editor closes its FDs before the swap as part of the graceful-refresh sequence anyway.

In both sub-options, the editor's chroot does not change. The editor's captured root vnode is `/var/sandbox/<sid>/root/`; on the next path lookup of `/workspace/foo`, the kernel walks the directory entry `workspace` and crosses into whichever volume is currently mounted (or whichever view the FSKit extension is currently serving) there. Provided the chroot is the wrapper, _not_ the FSKit mountpoint, the swap is transparent at the path-resolution level — same as the Linux mount swap.

Authoritative sources: [unmount(2)](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/unmount.2.html) (force-unmount semantics, vnode reclaim), [chroot(2)](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/chroot.2.html) (per-process semantics), [FSKit framework](https://developer.apple.com/documentation/FSKit) (`FSVolume.Operations`, `mount`/`unmount` lifecycle), and [XNU vfs_subr.c](https://github.com/apple/darwin-xnu/blob/main/bsd/vfs/vfs_subr.c).

Caveats — same shape as on Linux and Windows:

- Open FDs the editor holds against files inside the old branch are pinned to the old branch's vnodes (option 2a) or become dead-fs errors (option 2b). Either way the editor must close them before the swap as part of the graceful-refresh sequence.
- `FSEvents` watchers fire on inode-identified events; they continue to fire for the old branch's vnodes and never fire for the new branch until re-armed.
- Unified buffer cache is per-vnode; not corrupted because path lookups go through the FSKit layer, which is below the cache.

Optional belt-and-braces: a **DYLD interpose shim** can be injected into the editor process to translate any absolute paths it has cached in-process (e.g. Electron renderer modules that resolved a workspace path at startup and stored it as a string). This is feasible because VS Code, Cursor, and Windsurf all ship with the `com.apple.security.cs.disable-library-validation` and `com.apple.security.cs.allow-dyld-environment-variables` entitlements — `DYLD_INSERT_LIBRARIES` is honoured against the editor process without re-signing. The shim is not strictly required if all path strings are recomputed from the workspace folder URI at use time, which is the normal VS Code pattern, but is available if particular extensions are found to misbehave.

#### Windows — feasible, small sandbox-launcher change required

The existing Windows sandbox approach uses `subst` for drive-letter mapping, which is per-logon-session, not per-process — wrong granularity for retarget. Windows does have the right primitive: the per-process **device map**, set via the Native API `NtSetInformationProcess(hProcess, ProcessDeviceMap, &info, sizeof(info))` where `info.DirectoryHandle` is an NT object-manager directory containing the editor's view of drive letters and DOS device names (the `\??\` namespace). The map can be replaced on a running PID from outside given a process handle with `PROCESS_SET_INFORMATION`. Documented (insofar as Microsoft documents Native APIs) in `winternl.h`; in production use by Windows Server containers and silos.

The retarget recipe:

1. At sandbox launch, the agent-harbor sandboxer creates a per-sandbox NT directory `\??\<sandbox-id>` containing a symlink `W:` → `\Device\AgentFS-<branch-id>\branches\<initial-id>`.
2. It applies that directory as the editor's `ProcessDeviceMap` and launches the editor with `W:\workspace` as its workspace path.
3. When the daemon retargets, it opens the same `\??\<sandbox-id>` directory, replaces the `W:` symlink to point at the new branch's `\Device\` path, and re-applies the map (or just modifies the symlink target — symlinks in the NT object namespace can be deleted and recreated under a lock).

This requires the [Windows sandbox launcher](../Sandboxing/Local-Sandboxing-on-Windows.md) to switch from `subst` (or `DefineDosDevice` with `DDD_LUID_BROADCAST_DRIVE`) to `NtSetInformationProcess(ProcessDeviceMap)` for any editor that opts into live retargeting. Both APIs can coexist for backwards compatibility, but live retarget specifically requires the per-process device map.

Caveats — again editor-level, not OS-level:

- Existing `HANDLE`s the editor holds against files inside the old branch survive and continue to refer to the old branch's file objects. **Writes through those handles go to the old branch.**
- `ReadDirectoryChangesW` is handle-bound; existing watch handles keep firing for old-branch events. Must be re-armed.
- Windows cache manager is per-file-object (below the device-map layer) and is unaffected by the swap — no stale-cache hazard.
- Children of the editor process do **not** inherit the parent's device map by default — each spawned child needs an explicit `NtSetInformationProcess` call from the launcher, or initial-launch silo isolation.

#### Summary table

| OS      | OS-level primitive                                                                                                        | Required sandbox / adapter change                                                                                                                                                                    | Existing-FD writes after swap                                                                  |
| ------- | ------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Linux   | `open_tree(2)` + `move_mount(2)` (or `nsenter` + `mount --bind`)                                                          | None — current launcher already does `CLONE_NEWNS` + `--make-private /`                                                                                                                              | Pinned to old branch unless FDs closed first                                                   |
| Windows | `NtSetInformationProcess(ProcessDeviceMap)` on running PID                                                                | Switch the Windows sandbox launcher from `subst` to per-process device map for opt-in retargetable launches                                                                                          | Pinned to old branch unless handles closed first                                               |
| macOS   | Mount-swap at sub-path inside chroot, via (2a) FSKit extension "rebind branch" XPC or (2b) FSKit volume unmount + remount | macOS sandbox chroots editor at a _wrapper_ directory above the FSKit mountpoint; AgentFS FSKit adapter gains either a daemon-controlled current-branch view (2a) or multi-`FSResource` support (2b) | (2a) Pinned to old branch; (2b) become dead-fs errors. Either way the editor closes FDs first. |

### Editor-level coordination [status:proposed]

OS-level retargeting gets the kernel's _next_ path resolution onto the new branch; it does not by itself give the editor a coherent view of the new branch's state. Crucially, **OS file-watcher events across the swap are inadequate** — VS Code uses `@parcel/watcher` on top of inotify / ReadDirectoryChangesW / FSEvents, all of which have well-documented blind spots across bind-mount / device-map / volume-swap boundaries (see [Why an out-of-band manifest](Editor-Support.md#why-an-out-of-band-manifest) in the shared overview). The extension therefore relies on the daemon's **change manifest** (the response payload of `sandbox-retarget` — see [The retarget protocol](Editor-Support.md#the-retarget-protocol)) to drive a surgical, deterministic refresh rather than a "rescan everything" pass.

The full **graceful refresh** sequence:

1. **Pause input** to the affected window — display a non-blocking modal _"Switching to task B…"_.
2. **Flush dirty buffers** the user explicitly wants to keep. The extension iterates `vscode.workspace.textDocuments`, identifies docs under `/workspace`, and either:
   - **Migrate**: writes the dirty content to the corresponding path on the new branch (the "carry my unsaved changes across" mode — opt-in per task).
   - **Stash to daemon**: posts the dirty content to `POST /api/v1/sessions/<old-task>/stash` so it can be restored when the user comes back to task A.
   - **Discard**: drops the dirty content with a confirmation.
     Default: prompt the user with the choice.
3. **Close all editor tabs and terminals** that hold FDs under `/workspace`, since their handles are pinned to the old branch. Tabs are tracked via `vscode.window.tabGroups`; terminals via `vscode.window.terminals` (matched by CWD).
4. **Trigger the OS-level retarget** by calling `POST /api/v1/sessions/<new-task>/sandbox-retarget`. The daemon performs the platform-appropriate retarget (Linux `open_tree`+`move_mount`, Windows `NtSetInformationProcess(ProcessDeviceMap)`, macOS chroot-sub-path mount swap), then **returns the change manifest** (added/modified/deleted/tree-replaced per path) computed from the AgentFS branch diff. The editor process itself is not killed on any platform.
5. **Drive the file explorer and watchers off the manifest, not the OS notifications:**
   - For each `modified` path in the manifest, if a file watcher is registered, dispose and recreate it via `vscode.workspace.createFileSystemWatcher`. For each `deleted` path, dispose the watcher.
   - Refresh the file explorer with `vscode.commands.executeCommand('workbench.files.action.refreshFilesExplorer')`.
6. **Reload open editors** the user kept open: for each path the manifest marks `modified`, run `vscode.commands.executeCommand('workbench.action.files.revert', uri)` (which re-reads through the new mount); for `deleted` paths whose buffer the user kept open, close the tab.
7. **Synthesize LSP `workspace/didChangeWatchedFiles` notifications** for the affected paths. LSP's `workspace/didChangeWorkspaceFolders` is unreliable in practice (rust-analyzer, lua-language-server, and others either ignore it or partially handle it); `didChangeWatchedFiles` is reliable and matches the manifest's shape one-to-one. For language servers that don't honour it (a maintained allow-list), call the language-specific restart command: `typescript.restartTsServer`, `rust-analyzer.restartServer`, `pylance.restartServer`, etc. For unknown LSPs, fall back to `workbench.action.reloadWindow` only if the user has opted into aggressive reload (`agentHarbor.refresh.aggressive: true`).
8. **Refresh Source Control**: the extension's own SCM provider re-fetches the task's modified-files list; `git.refresh` is invoked on the built-in Git extension.
9. **Reopen editor tabs and terminals** at corresponding paths on the new branch. Terminal CWD is set to `/workspace` (the new branch).
10. **Resume input** — close the modal.

This is the **same sequence on all three OSes**; the only platform-specific work is at step 4 (which OS primitive the daemon uses). All three flow through a single `daemon.retargetSession()` API in the extension — the platform-specific details live in the daemon, not in the extension. The change manifest is the single signal that drives steps 5–8; OS file-watcher events are ignored during the refresh window.

### Models [status:proposed]

Two production models, with one complementary read-only mechanism.

#### Model A — Window-per-task (recommended for MVP)

One VS Code window per active task, rooted at the task's branch path. Switching tasks = focusing (or opening) the window for the destination task. Same as v1 of this spec.

Why this is the MVP recommendation:

- **It works identically on all three OSes without any sandbox-launcher or AgentFS-adapter changes.** Each window has a normal `file://` workspace rooted at the branch's real path; the OS does not need to do anything special.
- **Editor-level coordination cost is much lower.** Each window owns its own LSP / watchers / terminal CWD from the start; there is no graceful-refresh sequence to maintain, no edge case where a misbehaving extension keeps a stale FD.
- **The cost** — N tasks ≈ N extension hosts — is real but bounded; users with ≥ 10 simultaneous tasks rarely focus more than 2–3 at a time, and idle windows can be closed without losing daemon state.

This is the recommended default for the MVP. Model B below adds the same-window experience on top, opt-in, and is delivered after Model A.

#### Model B — Single-window live retarget (opt-in, all three OSes)

The user runs **one** VS Code window. Selecting a different task in the sidebar performs the OS-level retarget + graceful refresh described above. Enabled by `agentHarbor.workspaceMode: "single-window-live-retarget"`. Default remains `"window-per-task"`.

Phased delivery (the _UX_ is identical on every OS once shipped; the engineering work is per-platform):

- **Phase 1** (Linux): the daemon adds the `POST /api/v1/sessions/<id>/sandbox-retarget` endpoint; the daemon implementation uses `open_tree`+`move_mount`; the extension adds the graceful-refresh sequence behind a flag.
- **Phase 2** (Windows): the Windows sandboxer switches from `subst` to `NtSetInformationProcess(ProcessDeviceMap)` for opted-in editors; the daemon's `sandbox-retarget` endpoint gains a Windows implementation.
- **Phase 3** (macOS): the macOS sandbox launcher chroots the editor at a wrapper directory with `/workspace` as a sub-mount; the AgentFS FSKit adapter gains daemon-controlled branch rebinding (sub-option 2a) and/or multi-`FSResource` support (sub-option 2b) per the macOS feasibility analysis above; the daemon's `sandbox-retarget` endpoint gains a macOS implementation.

The MVP ships Model A first because Model A works on every OS today with no changes to the AgentFS adapter or sandbox launcher. Model B is a power-user feature: (a) materially more complex than Model A, (b) more failure modes (a misbehaving extension holding stale FDs can write to the old branch), (c) requires changes to the sandbox launcher on Windows and to the FSKit adapter on macOS. Done well, however, it lets a user with 20 active tasks keep a single VS Code window open and never window-switch.

#### Model C — Virtual filesystem provider for read-only preview

Complementary to either A or B. The extension registers a `FileSystemProvider` for `agentfs:` URIs so the user can preview files on tasks they are not currently focused on, without switching. The provider asks the daemon for file content via `GET /api/v1/branches/<bid>/files/<path>` for local branches, and for foreign branches the daemon transparently lazy-fetches blobs over the content-addressed sync path defined in [Cross-Machine Branch Sharing](../AgentFS/Cross-Machine-Branch-Sharing.md). From the extension's perspective there is no difference between a local and a foreign branch — the daemon hides the locality.

When the user opens an `agent-harbor://fs/branch/<bid>?host=<host>` OS-level URL, the extension's [URI handler](#uri-handler) asks the daemon to import the branch, receives a local mount path in return, and opens it as a regular `file://` workspace (Model A behaviour). This is the same code path as Model A; the URL handler is the entry point that triggers a remote import first.

#### Model D — Multi-root worktree workspace (opt-in)

AgentFS branches are semantically very close to git worktrees: each is an isolated working directory tree forked from a common base. VS Code shipped first-class git-worktree support in [1.103](https://code.visualstudio.com/updates/v1_103) (built-in `Git: Create / Open / Delete / Migrate Worktree` commands, `git.detectWorktrees` discovery, worktrees rendered as children of the parent repo in the Source Control Repositories view) and the 1.107 "Agent HQ" feature explicitly uses worktrees for background-agent isolation. Model D treats each AgentFS branch the user is actively working on as a **workspace folder in a single multi-root VS Code window**.

Mechanism:

- One VS Code window per user, with a multi-root workspace (`*.code-workspace`). Folder index 0 is a stable "home" placeholder (the user's normal project root, or a synthetic root if none) so the first-folder swap that would restart the extension host (see Model B) is never triggered.
- When the user picks a task in the sidebar, the extension calls `vscode.workspace.updateWorkspaceFolders(start, deleteCount, ...folders)` to splice the task's branch path into the workspace as a non-first folder named `task-<id> · <title>`. This is a hot operation — no reload, just an `onDidChangeWorkspaceFolders` event ([VS Code multi-root docs](https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces)).
- When the task is dismissed, the same call removes the folder.
- The File Explorer shows N folders, one per active task plus the home placeholder. Built-in Git's worktree detection (`git.detectWorktrees: true`, default) renders each as its own repository in the Source Control Repositories view.
- The sidebar's "focused task" highlights _which_ folder the timeline is bound to but does not constrain the user from opening files in any of them — switching focus is a sidebar-only operation, not a workspace operation.

Pros:

- Single window. Side-by-side comparison of two tasks (split-editor with files from different folders) is trivial.
- Heavy reuse of VS Code's worktree infrastructure: status-bar branch indicator per folder, per-folder Git status, `Git: Compare with Workspace`, `Git: Migrate Worktree Changes…` all work out of the box.
- No sandbox-launcher or AgentFS-adapter changes — works on Linux, macOS, Windows identically.
- Aligns with the two open Microsoft issues asking for exactly this integration — [#311148](https://github.com/microsoft/vscode/issues/311148) (Agents App: multi-root + worktrees + cross-repo tracking) and [#311858](https://github.com/microsoft/vscode/issues/311858) (group terminals/editors/agents per worktree). Neither is claimed by the VS Code team.
- The existing community extension [`git-worktree-manager`](https://github.com/jackiotyu/git-worktree-manager) validates the basic UX — it does the manual version of this for git worktrees and has 250+ stars.

Cons:

- **Per-folder LSP** is the load-bearing weakness. `rust-analyzer` is documented to run one instance per window and largely ignore per-folder settings (tracking issue [rust-analyzer#1104](https://github.com/rust-lang/rust-analyzer/issues/1104) and dependents [#16791](https://github.com/rust-lang/rust-analyzer/issues/16791), [#17086](https://github.com/rust-lang/rust-analyzer/issues/17086), [#17810](https://github.com/rust-lang/rust-analyzer/issues/17810)). `tsserver` shares one server across folders (a community extension exists for the multi-host case). Pylance/pyright handle multi-root cleanly. Practical implication: for Rust-heavy users, Model D works well only when all tasks share a toolchain; cross-toolchain tasks regress in Rust LSP fidelity.
- **Terminal CWD picker**: VS Code prompts "Select working directory for new terminal" when several folders are open. Mitigation: the extension contributes a per-folder `terminal.integrated.cwd` and a "Open Terminal in Focused Task" command (`agentHarbor.openTerminalInFocused`) so the common case is silent.
- **Tasks/launch configs**: per-folder `.vscode/{tasks,launch}.json` works; workspace-level `tasks.json` is restricted to `shell`/`process` types per [docs](https://code.visualstudio.com/docs/editing/workspaces/multi-root-workspaces). Acceptable for most agent workflows; flagged for users with debugger-heavy setups.
- **Search and find-in-files** span all folders by default. The sidebar provides a _Scope to Focused Task_ toggle that sets `search.searchEditor.defaultNumberOfContextLines` and the search root via `vscode.commands.executeCommand('workbench.action.findInFolder', focusedFolderUri)`.
- **Source Control panel clutter** at 5+ active tasks. The built-in Git extension renders each folder as a separate repository; long-standing issue [microsoft/vscode#251392](https://github.com/microsoft/vscode/issues/251392) requests a flat-mode SCM view for exactly this case. We can ship a small custom view that groups by task in our own SCM provider while the built-in provider stays as a fallback.
- **`vscode.scm` does not let one extension nest multiple `SourceControl` instances under a parent header** — the worktree-as-child rendering in the built-in Git extension is internal. The extension's own per-task SCM groups will sit at top level, ordered by registration. Acceptable; visually distinct from Git's groups.

This is offered as the opt-in `agentHarbor.workspaceMode: "multi-root-worktrees"` — _not_ the MVP default, but the recommended path for users who actively juggle 3–8 simultaneous tasks. It composes cleanly with Model C (read-only preview of tasks not currently in the workspace) and with Model A (right-click a task → "Open in new window" still available).

#### Model selection: how to choose

| Workspace mode                          | Best for                                                                                        | Cost                                                                                              | Defaults to     |
| --------------------------------------- | ----------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- | --------------- |
| `window-per-task` (Model A)             | 1–3 active tasks, isolation, simplicity                                                         | N extension hosts; window-switch ceremony                                                         | MVP default     |
| `multi-root-worktrees` (Model D)        | 3–8 active tasks, side-by-side comparison, native VS Code worktree feel                         | LSP quirks (rust-analyzer in particular); SCM panel clutter at scale                              | Phase 2 opt-in  |
| `single-window-live-retarget` (Model B) | ≥10 active tasks, monolithic-window preference, willingness to accept graceful-refresh ceremony | Most complex code path; failure modes for misbehaving extensions; per-OS sandbox-launcher changes | Phase 3+ opt-in |

Model C (the read-only `agentfs://` preview provider) is enabled in all three modes.

### Cross-task file open [status:proposed]

When the user is focused on Task A and clicks an `edited` card from Task B in the sidebar:

1. Default (`agentHarbor.openCrossTaskFiles: "preview"`): open the file as `agentfs://<task-B-branch>/<path>` in a read-only editor with a banner _"Read-only preview from Task B."_ (Model C.)
2. With `"switch"`: depends on `agentHarbor.workspaceMode`:
   - Under `"window-per-task"` (default): open a new window at Task B's branch (Model A).
   - Under `"single-window-live-retarget"`: retarget the current window to Task B (Model B) and reveal the file there.

### What is explicitly out of scope [status:proposed]

- **AgentFS-internal per-process FS view swap.** The [AgentFS Branch-Directory architecture](../AgentFS/Branch-Directory-Architecture.md) deliberately rejects that approach because of VFS-cache pollution. All retargeting in this spec happens _above_ AgentFS — at the OS-mount layer (Linux + macOS) or at the NT device-map layer (Windows).
- **External chroot retarget.** No Unix shipping today exposes a `chroot_pid()` syscall, and `chroot(2)` is not retroactively inherited by children that have already forked. The macOS approach therefore swaps the mount _under_ the editor's existing chroot rather than trying to change the chroot itself.
- **Transparent migration of open file descriptors.** On every platform, FDs the editor has already opened keep pointing at the old branch's files (or become dead-fs errors under `MNT_FORCE`). The extension closes them as part of the graceful-refresh sequence; this is not negotiable.
- **A custom-scheme primary workspace** (`agentfs://...` as the only workspace folder). VS Code's [Virtual Workspaces guide](https://code.visualstudio.com/api/extension-guides/virtual-workspaces) is explicit that terminals, debug, tasks, and any `URI.fsPath`-dependent extension are disabled or broken when the workspace root is on a non-`file://` scheme. The extension wants those to work.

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

- The `quickDiffProvider` returns `agentfs://<task-branch-base>/<path>` for each resource, which makes VS Code's gutter-diff and _Open Changes_ commands work transparently against the task's base commit.
- The `inputBox` accepts a commit message and, when submitted, calls `POST /api/v1/sessions/<id>/checkpoint` so the agent's working state is checkpointed with a human-authored note. (The agent does not auto-commit; checkpoints are explicit.)
- The built-in Git provider is _not_ disabled; users can still operate on the repository's `.git` directly. The extension's SCM group coexists.

> [status:proposed] **Why a custom SCM provider instead of relying on the built-in Git extension?** Because the AgentFS branch a task runs on may not be a real Git branch (it's a filesystem branch); the agent's work-in-progress lives in the AgentFS overlay until promoted to a Git commit. The custom provider surfaces _what the agent has changed in this task_, which is the metric that matters in the editor.

## Terminal Integration

- **Terminal CWD**: when the user opens a terminal in a window rooted at a task's branch, it inherits the workspace folder as CWD (the branch path). This is automatic — the extension does nothing special.
- **Agent shell**: a contributed command _Agent Harbor: Open Agent Shell_ opens a terminal that targets the agent's pty (so the human can paste commands the agent would see). Routed through `POST /api/v1/sessions/<id>/terminal` (existing endpoint). [status:proposed]

## Configuration

Contributed under the `agentHarbor.*` namespace, surfaced in VS Code's Settings UI:

| Key                                       | Scope   | Default           | Description                                                                                                                                                                                                                                                    |
| ----------------------------------------- | ------- | ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agentHarbor.daemonUrl`                   | machine | (auto)            | Override the auto-discovered daemon URL.                                                                                                                                                                                                                       |
| `agentHarbor.autoStartDaemon`             | machine | `true`            | Launch `ah webui --background` if not running.                                                                                                                                                                                                                 |
| `agentHarbor.workspaceMode`               | window  | `window-per-task` | One of `window-per-task` (Model A) \| `multi-root-worktrees` (Model D) \| `single-window-live-retarget` (Model B). See [Task-to-Workspace Coupling](#task-to-workspace-coupling) for the tradeoffs; Model B requires the daemon's `sandbox-retarget` endpoint. |
| `agentHarbor.sidebar.surface`             | machine | `both`            | One of `webview` \| `chat-sessions` \| `both`. `webview` uses only the bespoke sidebar; `chat-sessions` integrates only into Agent HQ via the proposed `chatSessionsProvider` API (Insiders / when stable); `both` ships them in parallel.                     |
| `agentHarbor.openCrossTaskFiles`          | window  | `preview`         | `preview` \| `switch`. Controls cross-task file-open behaviour.                                                                                                                                                                                                |
| `agentHarbor.sidebar.defaultExpanded`     | window  | `true`            | Whether the Active Tasks accordion starts expanded.                                                                                                                                                                                                            |
| `agentHarbor.sidebar.activityCardDensity` | window  | `comfortable`     | `compact` \| `comfortable`. Matches the WebUI's density toggle.                                                                                                                                                                                                |
| `agentHarbor.voiceInput.mode`             | window  | `disabled`        | `disabled` \| `click-to-talk` \| `hold-to-talk` \| `always-on`.                                                                                                                                                                                                |
| `agentHarbor.theme`                       | window  | `follow-editor`   | `follow-editor` \| `light` \| `dark`. Maps to the WebUI's theme tokens.                                                                                                                                                                                        |
| `agentHarbor.notifications.inputRequired` | machine | `notification`    | `silent` \| `notification` \| `modal`.                                                                                                                                                                                                                         |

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

## URI Handler

The extension registers a `vscode://` URI handler for the path `agent-harbor.agent-harbor/open`. The `agent-harbor://` OS-level handler ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md)) translates `agent-harbor://task/<id>` and `agent-harbor://fs/branch/<bid>` URLs to `vscode://agent-harbor.agent-harbor/open?...`. The extension handles:

- `?task=<id>` — focus or open a window for the task.
- `?branch=<bid>[&host=<host>][&token=<t>]` — ask the daemon to import the branch (per [Cross-Machine Branch Sharing](../AgentFS/Cross-Machine-Branch-Sharing.md)), then open a window at the resulting local mount path.
- `?snapshot=<sid>[&host=<host>][&token=<t>]` — same, for a snapshot. Opens in read-only mode (snapshots are immutable).
- `?path=<path>` (combined with any of the above) — reveal/open that specific path within the branch/snapshot.

On receipt, the extension:

1. Ensures the daemon is reachable.
2. For `task=`, looks up the task and finds its branch path. For `branch=` / `snapshot=`, asks the daemon to import the identifier (locally-known or cross-machine, per the URL's `host`/`token`) and waits for a local mount path. The webview shows a _Fetching branch…_ placeholder during the import.
3. Focuses (or opens) a window rooted at that path, optionally revealing the requested `path=`.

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

- The shared `ActivityTimelineVM`, `ModifiedFilesVM`, `DraftCardVM`, `SessionListVM`, `RetargetVM`, `ReplyInputVM`, `FocusedTaskVM`.
- The VS-Code-specific `WorkspaceFoldersVM` (Model D folder splicing + per-folder SCM grouping), `SidebarSurfaceVM` (webview vs `chatSessionsProvider` dispatch), `UriRouteVM` (`agent-harbor://...` URL parsing and dispatch), `GracefulRefreshVM` (the consumer of the change manifest that decides which VS Code commands to run).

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
│   ├── workspace-fixture.ts   # Prepares a temp workspace + AgentFS-style branch dirs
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
│   ├── workspace/             # Model A / D / B selection and behaviour
│   │   ├── window-per-task.e2e.ts
│   │   ├── multi-root.e2e.ts
│   │   └── live-retarget.e2e.ts        # gated on `agentHarbor.workspaceMode`
│   ├── scm/                   # SCM provider + QuickDiffProvider
│   │   └── per-task-scm.e2e.ts
│   ├── uri/                   # URI handler — task URLs and agent-harbor://fs/...
│   │   └── uri-handler.e2e.ts
│   └── deep/                  # Slow, full-flow scenarios (cross-task preview, etc.)
│       ├── cross-task-preview.e2e.ts
│       └── retarget-graceful-refresh.e2e.ts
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
- **Scenario-driven mode** (canonical for `specs/ui/*`, `specs/workspace/*`, `specs/scm/*`, `specs/uri/*`, `specs/deep/*`): mirrors the [Editor Support testing architecture](Editor-Support.md#layer-2--scenario-driven-host-integration-tests-statusproposed) and the project's [Unified E2E pattern](../../../tests/unified-e2e/Unified-E2E-Test-Design.md). The before-all fixture spawns a **real `ah webui` daemon** plus a **real `LlmMockServer`** loaded with a [scenario YAML](../Scenario-Format.md) file from the shared `tests/ide-e2e/scenarios/` library, plus optional fleet executors. The test posts one kick-off prompt via `POST /api/v1/tasks`, then drives the editor and asserts on the rendered surface. All agent activity the sidebar consumes is the result of real production code reacting to the scripted LLM responses.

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

A small number of nightly scenarios run the same Layer-2 specs against a real `ah webui --background` instance with a real AgentFS branch, verifying that the wire protocol matches what the extension expects. Same WDIO suite, different fixture.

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

- **VS Code**: minimum engine `^1.95.0` (December 2024). Required for `WebviewView.retainContextWhenHidden` in stable, the modernized TreeView APIs, and the `vscode.l10n` i18n surface. [status:proposed]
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
| 7   | `agentfs:` FileSystemProvider for cross-task preview (Model C).                             | Requires daemon endpoint `GET /branches/<id>/files/<path>`.                                                                                                                                                                                                 |
| 8   | Source Control provider with `QuickDiffProvider`.                                           | Requires Model C.                                                                                                                                                                                                                                           |
| 9   | URI handler for `ah://task/...` and `agent-harbor://fs/...`.                                | Round-tripped with the OS-level `agent-harbor://` handler.                                                                                                                                                                                                  |
| 10  | Multi-root worktree workspace (Model D).                                                    | Uses `vscode.workspace.updateWorkspaceFolders`; integrates with the built-in Git extension's worktree commands; contributes a "Scope to Focused Task" search action and `terminal.integrated.cwd` per folder to suppress the CWD picker in the common case. |
| 11  | `chatSessionsProvider` integration.                                                         | Publishes tasks as chat sessions in Agent HQ; renders activity timeline as chat-session content; surfaces changed files in the Changes panel. Available on Insiders first; stable when the API graduates.                                                   |
| 12  | Live-retarget — Linux (Model B, Phase 1).                                                   | Adds `POST /api/v1/sessions/<id>/sandbox-retarget` to the daemon; daemon uses `open_tree`+`move_mount`. Extension implements graceful refresh.                                                                                                              |
| 13  | Live-retarget — Windows (Model B, Phase 2).                                                 | Windows sandboxer switches to `NtSetInformationProcess(ProcessDeviceMap)` for opted-in editors; daemon's `sandbox-retarget` gains a Windows implementation.                                                                                                 |
| 14  | Live-retarget — macOS (Model B, Phase 3).                                                   | macOS sandbox launcher chroots editor at a wrapper directory above the FSKit mountpoint; FSKit adapter gains a daemon-controlled current-branch view (or multi-`FSResource` mode); daemon's `sandbox-retarget` gains a macOS implementation.                |
| 15  | Marketplace + Open VSX publishing.                                                          | Phase 2.                                                                                                                                                                                                                                                    |

Detailed sequencing belongs in a separate `.status.md` file once this PRD is approved.

## Risks

| Risk                                                                                                                                                                | Likelihood           | Impact           | Mitigation                                                                                                                                                                                                                              |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- | ---------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Extracting `webui/shared/` is harder than expected because of SolidStart-only modules in shared components.                                                         | Medium               | High (blocks #3) | Audit early; carve out a SolidStart-free sub-tree before starting the extension.                                                                                                                                                        |
| Webview bundle size grows past the 250 KB budget.                                                                                                                   | Medium               | Medium           | Code-split per route within the webview; lazy-load the task-entry form.                                                                                                                                                                 |
| Window-per-task UX feels heavyweight to users running ≥3 simultaneous tasks.                                                                                        | Medium               | Medium           | Ship Model D (multi-root worktrees) as the first opt-in escape hatch — it requires no sandbox or AgentFS changes and reuses VS Code's worktree infrastructure. Model B (live retarget) is the deeper escape hatch for ≥10 active tasks. |
| Model D's per-folder LSP behaviour degrades for rust-analyzer users with cross-toolchain tasks.                                                                     | Confirmed gap        | Medium           | Document the limitation; recommend Model A or Model B for cross-toolchain workflows; track [rust-analyzer#1104](https://github.com/rust-lang/rust-analyzer/issues/1104) for upstream fixes.                                             |
| The `chatSessionsProvider` API is proposed-only at extension time; ships on Insiders before stable.                                                                 | Medium               | Low              | Default `agentHarbor.sidebar.surface = "webview"` until the API graduates; `both` becomes the default once stable. The bespoke webview is always available as a fallback.                                                               |
| A misbehaving extension keeps stale FDs across a live retarget and writes to the previous branch.                                                                   | Medium under Model B | High             | Default to Model A; require explicit `agentHarbor.workspaceMode` opt-in for Model B; document the known set of LSPs / extensions verified safe; offer a "safe-extensions only" toggle.                                                  |
| The macOS FSKit adapter change (Model B Phase 3) is more invasive than expected — current AgentFS macOS uses a single FSKit volume with branches as subdirectories. | Medium               | Medium           | Two viable approaches (in-extension current-branch swap vs multi-`FSResource`); pick whichever is simpler after a spike during Phase 3 design. The Phase 1 + 2 milestones do not depend on this.                                        |
| `vscode.git` extension API breaks across Cursor/Windsurf forks.                                                                                                     | Low                  | Medium           | Feature-detect; fall back to shelling out to `git`.                                                                                                                                                                                     |
| Daemon does not yet expose `GET /branches/<id>/files/<path>` — required for cross-task preview.                                                                     | Confirmed gap        | Medium           | Add the endpoint as part of milestone #7.                                                                                                                                                                                               |
| Some third-party language servers behave badly under multi-root mode.                                                                                               | Medium               | Low              | Document; default to window-per-task.                                                                                                                                                                                                   |

## Open Questions

1. [status:open] Should `webui/shared/` extraction land before, alongside, or after the extension MVP? Landing it before is cleanest but slows time-to-first-demo.
2. [status:open] Where does the `GET /api/v1/branches/<id>/files/<path>` endpoint live in the REST spec? It is not currently part of [REST API](../REST-Service/API.md). Proposed to add under the existing `/branches` resource; needs spec sign-off.
3. [status:open] Remote-cluster support: should the extension's daemon discovery support a remote `ah webui` over HTTPS, or do we ship a separate "remote" mode? Probably the latter, paired with the existing [Remote-Mode](../Remote-Mode.md) spec.
4. [status:open] The Windows sandbox launcher currently uses `subst` (per [Local-Sandboxing-on-Windows.md](../Sandboxing/Local-Sandboxing-on-Windows.md)). Model B Phase 2 requires switching to `NtSetInformationProcess(ProcessDeviceMap)`. Should this become the default Windows sandbox approach unconditionally (so that retarget is always available), or stay opt-in to avoid disturbing the existing tested-good `subst` path? The Native API call is undocumented but stable since Windows 2000; Windows Server containers rely on it in production.
5. [status:open] macOS Model B sub-option choice: (2a) FSKit extension exposes a daemon-controlled "current branch" view at a stable mountpoint (no unmount, vnodes preserved), or (2b) per-branch FSKit volumes with unmount + remount (cleaner architecturally, dead-fs errors on stale FDs). 2a is the lower-risk path because it avoids `MNT_FORCE` semantics; 2b matches the multi-volume model the FSKit framework is presumed to grow toward in future macOS releases. A spike during Phase 3 design should make the call.
6. [status:open] LSP restart on retarget is currently per-language: should the extension carry a maintained list of known-good "tell LSP X to reload" commands, or rely on each LSP extension to react to `onDidChangeWorkspaceFolders`? The Explore research found most LSPs ignore that event in practice; a maintained list is probably necessary.
7. [status:open] In Model A (window-per-task), how does cross-window focus work on Linux/Wayland where window activation is restricted? Likely needs a daemon-side notification ("user wants focus") plus an in-extension toast in the target window with a _Focus_ button as a fallback.
8. [status:open] Should the extension auto-pin the focused task to the user's OS taskbar / Dock badge (via VS Code's badge API or a fallback) when input is required? Or only via VS Code notifications?
9. [status:open] How is theme parity maintained between the webview (CSS variables: `var(--vscode-editor-background)`) and the WebUI (Tailwind tokens)? Most likely answer: the WebUI shared package exposes a token mapping consumed via CSS variables, and the extension provides a thin VS Code → WebUI token bridge.
10. [status:open] In Model D, when a task is removed from the workspace (the user closes a folder), should its activity-timeline subscription be torn down or kept alive? Keep-alive matches the "ambient awareness" model the WebUI dashboard uses (you see N tasks running even when you're not focused on them); tear-down matches the workspace-folder semantic. Probably keep-alive at the daemon level, tear down the UI binding when the folder is removed — but worth user testing.
11. [status:open] Model D's per-folder SCM panel becomes cluttered at 5+ active tasks. Track [microsoft/vscode#251392](https://github.com/microsoft/vscode/issues/251392) (flat-mode SCM) for an upstream fix. In the meantime, should we ship a "compact SCM" custom view that groups our per-task SCM providers into a single tree? Probably yes for Model D users.
12. [status:open] Should agent-harbor file feature requests / contribute PRs to microsoft/vscode for [#311148](https://github.com/microsoft/vscode/issues/311148) (multi-root + worktrees in Agents App) and [#311858](https://github.com/microsoft/vscode/issues/311858) (group terminals/editors/agents per worktree)? Both are unclaimed by Microsoft and both reduce the work we'd have to do in Model D. Worth weighing engineering investment vs in-extension workarounds.
