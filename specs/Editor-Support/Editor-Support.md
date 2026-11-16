---
title: Editor Support — Overview
status: proposed
last_updated: 2026-05-19
---

# Editor Support

Agent Harbor runs many AI coding agents in parallel, each isolated in its own AgentHarborFS branch. Most of the existing surface area for monitoring and steering those agents lives in the [WebUI](../WebUI-PRD.md) and [TUI](../TUI-PRD.md). The Editor Support initiative brings the same surface area _inside the developer's editor_, so a developer can supervise active tasks without leaving the place where they read code.

This folder contains three sibling product requirements documents — one per editor family — that share a common feature catalog and a common backend integration story, while each adapting the UI to the host editor's idioms.

## Documents

| Document                                          | Editor                                                                      | Status   |
| ------------------------------------------------- | --------------------------------------------------------------------------- | -------- |
| [VS Code Extension PRD](VS-Code-Extension-PRD.md) | VS Code, Cursor, Windsurf, VSCodium (anything that runs VS Code extensions) | proposed |
| [Emacs Extension PRD](Emacs-Extension-PRD.md)     | GNU Emacs 29+ (also Doom, Spacemacs)                                        | proposed |
| [Vim Extension PRD](Vim-Extension-PRD.md)         | Neovim 0.10+ (primary), Vim 9+ (best-effort)                                | proposed |

## Why three specs, not one

The feature set is shared but the implementation diverges sharply:

- **VS Code** is a sandboxed Chromium-based editor. The sidebar is a webview that can host SolidJS components shared verbatim with the WebUI. The hard problem is coordinating one branch-rooted window per task, multi-root branch workspaces, and read/write BranchFS protocol workspaces without assuming an arbitrary already-running VS Code process can be retargeted after launch.
- **Emacs** has full filesystem and process access; the hard problem is rendering an activity timeline in a buffer-oriented UI without inventing a new widget toolkit. Live workspace switching is trivial (`default-directory`, buffer reload).
- **Vim/Neovim** has a similar advantage to Emacs (full process access, live `:cd`), and Neovim's modern UI primitives (floating windows, virtual text, extmarks) cover the timeline rendering. Vim 9 support is best-effort because of UI limitations.

Splitting the specs lets each one be concrete about its host editor without pretending the others have the same primitives.

## Shared feature set (the contract every editor must meet)

Every editor extension implements, at minimum, the following surface — derived from the [WebUI Task Details](../WebUI-PRD.md) page and the [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md):

1. **Sidebar / dedicated buffer** docked at the side of the editor, showing:
   - A **New Task** affordance at the top that opens a blank-chat task entry. [status:proposed]
   - An **Active Tasks accordion** listing tasks visible to the current user. When collapsed it shows the task count and behaves as a dropdown; when expanded it shows the task list like the WebUI dashboard's session list. [status:proposed]
   - A **currently-running-agents counter** and an **activity stream picker** for the focused task (so the user can switch between, e.g., the implementation agent, a code-review agent, and a follow-up agent for the same task). [status:proposed]
   - The **Agent Activity timeline** for the focused task — the same stream of `thought`, `ran`, `edited`, `read`, `completed`, `user`, `plan`, `llm_request` cards rendered by `<ActivityTimeline>` in the WebUI. [status:proposed]
2. **Workspace coupling**: when the user focuses a task in the sidebar, the editor either opens/focuses the window rooted at that task's branch, adds/focuses that branch as a workspace folder, or opens a protocol-backed branch filesystem view. Mutable branch heads are read/write through that protocol view; snapshots, base revisions, and branches reached with read-only capability tokens stay read-only. OS-level in-place process retargeting is no longer a product feature. The exact mechanism differs per editor — see each PRD's "Task-to-Workspace Coupling" section. [status:proposed]
3. **New-task entry**: a minimal task-entry form (prompt, repository, agent selection) that posts to `POST /api/v1/tasks` via the [REST Service](../REST-Service/API.md). [status:proposed]
   - **Stopped and interrupted sessions** show as `Stopped` and `Interrupted`, each its own state and marked resumable, never as a failure (operator decision, 2026-11-12, [Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12), decision 5). Exactly a `stopped` or `interrupted` session is resumable, unless the session record carries an explicit `resumable` boolean, which then decides. VS Code's chat-session item carries no `ChatSessionStatus` and says `Stopped` or `Interrupted` in its description and tooltip; the Emacs sidebar and the Neovim panel (and its Vim 9 fallback) write the status word in its own face or highlight group (`agent-harbor-status-stopped` / `-interrupted`, `AgentHarborStatusStopped` / `AgentHarborStatusInterrupted`), not the failure one, followed by `(resumable)`. The VS Code, Emacs and Neovim plugins implement it; a JetBrains plugin does not exist yet and will follow the same rule. [status:implemented]
   - **Resume** (amended 2026-11-14 when building the rule above): every plugin offers a resume action for a resumable session, which sends `POST /api/v1/sessions/{id}/resume` ([REST Service § Pause / Resume](../REST-Service/API.md#pause--resume)) for the task's newest resumable session, and refuses a task with none (or with a session still live) with a message and no request. The four clients share one rule set: a task's sessions are ordered newest first by start time (`startedAt`, else `createdAt`; ties by id), never by the order the server lists them in; a session is live while its status is `queued`, `pending`, `provisioning`, `running`, `pausing`, `paused`, `resuming`, `stopping` or waiting for input; and a task with a resumable session shows that session's status, so `resumable` never stands beside a failure (a task holding a failed and a stopped session shows `Stopped`, resumable). The daemon answers the resume only once the session is forked and launched, so each client sends it without blocking the editor (Emacs `url-retrieve`, Neovim `vim.system` with an exit callback, Vim `job_start`; VS Code's request is already asynchronous), shows the task as `resuming <id>…` while it is in flight, refuses a second resume of that task meanwhile, and waits up to 90 s. Past that it says it stopped waiting and the server may not have finished the resume, and refreshes. It does not say the resume will happen: the daemon runs the fork, import and launch inside the request, and a client that stops waiting closes the connection, which can stop the resume partway (a server defect tracked separately). A timeout is read from curl's exit code 28 or the client's own timer, never from the text of an error. A paused or pausing session is dormant on the server; it blocks a sibling's resume like a live one, and VS Code shows it with no `ChatSessionStatus` and `Paused` / `Pausing` in the description. VS Code: the `Agent Harbor: Resume Session` command (`agentHarbor.chatSessions.resume`), in the chat-session item's context menu (`chat/chatSessions`) and the command palette, which offers a quick-pick of the resumable tasks; the sidebar webview (the default surface) shows the same `Stopped` / `Interrupted` label with a `resumable` marker and a Resume button that runs the same command. Emacs: `agent-harbor-sidebar-resume-session`, bound to `R` in the sidebar and acting on the task at point (else the focused task), also a `[Resume]` button on the focused task's action line. Neovim: `C` on a panel row (else the focused task) and `:AgentHarborResume [task-id]`, also a `[Resume]` line under the focused task's actions, where `<CR>` resumes; the Vim 9 fallback has `:AgentHarborResume [task-id]`. [status:implemented]
4. **Feedback responses**: when an active task is in the "input required" state, the sidebar surfaces the request and lets the user respond in-place. [status:proposed]
5. **External-editor task prompts**: when `ah task create` (or `ah plan`) runs in a terminal with no `--prompt`, it launches `$EDITOR` on a recognizably named scratch file. The Emacs and Vim integrations activate a task-prompt mode on that file and offer completion on the dashboard's `/`, `~` and `@` triggers, sourced from `ah autocomplete`. This is a second, independent entry path from the sidebar's task-entry form: the editor is a sub-process of `ah` and the prompt is plain text in a file, not a REST payload. See the [Editor scratch-file contract](../CLI/task.md#editor-scratch-file-contract). [status:implemented]

## Shared architecture (the parts that don't vary)

- **`ah` as the completion authority**. Prompt-text completion (`/`, `~`, `@`) is never reimplemented per editor. Every integration shells out to [`ah autocomplete`](../CLI/completion.md#ah-autocomplete), which owns both the token rules and the candidate vocabulary, so no editor can drift away from the TUI dashboard's prompt textarea.
- **REST + SSE client**. All extensions talk to the local `ah webui` daemon's REST API for task CRUD and to its SSE stream for live activity events. The TypeScript client lives in [`js-libs/rest-client`](../../js-libs/rest-client/) and [`js-libs/sse-client`](../../js-libs/sse-client/); the equivalent Emacs Lisp and Lua clients are scoped in their respective PRDs.
- **Daemon discovery**. Extensions discover the running `ah webui` process via the PID file documented in [Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md#pid-file-and-port-discovery), and auto-launch the daemon when absent. The same mechanism that the Electron app uses.
- **AgentHarborFS branches as real paths**. Each task's filesystem branch is exposed at a real path under the AgentHarborFS mount (e.g. `/mnt/agentharborfs/branches/<branch-id>/` on Linux, `/Volumes/AgentHarborFS/branches/<branch-id>/` on macOS, `X:\branches\<branch-id>\` on Windows). This is the established Branch-Directory architecture described in [AgentHarborFS-Per-process-FS-mounts.md](../AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md) and [Branch-Directory-Architecture.md](../AgentHarborFS/Branch-Directory-Architecture.md). Opening an editor window, frame, tab, or workspace folder at one of these real paths remains the highest-fidelity local model because terminals, debuggers, file watchers, and language tools see an ordinary filesystem.
- **Protocol-backed BranchFS views**. Editors also expose branches through host-native virtual-file mechanisms: VS Code `FileSystemProvider` URIs, Emacs file-name handlers / TRAMP-style virtual names, and Vim/Neovim `BufReadCmd` / `BufWriteCmd` handlers plus a daemon-backed directory browser. The BranchFS provider is read/write for mutable branch heads and read-only for immutable snapshots/base revisions or branches opened with read-only tokens. This is the primary way for an editor instance that is not launched inside a branch to inspect and, when permitted, edit local or imported remote Agent Harbor branches.
- **Daemon-emitted change manifest**. The daemon's `sandbox-diff` endpoint returns a per-file diff between branch heads and remains the canonical refresh signal. The retired `sandbox-retarget` endpoint now returns `410 Gone`; editor work must use BranchFS provider events and `sandbox-diff` instead of OS-level process retargeting. The manifest is _not_ derived from OS-level FS notifications, which are inadequate for this purpose (see [Why an out-of-band manifest](#why-an-out-of-band-manifest)).
- **Terminal-multiplexer adapter**. For editors that live inside a terminal (Vim, Emacs in `-nw` mode, terminal Neovim), the "open this task in a new editor instance" gesture is routed through the existing [Mux trait + AH adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension does not spawn terminals itself; it asks the AH multiplexer layer to create a window/tab/pane at the new branch path and launch the editor there.
- **Cross-machine URLs**. `agent-harbor://fs/branch/<bid>` and `agent-harbor://fs/snapshot/<sid>` URLs identify branches and snapshots with content-verifiable identifiers that work across machines. Local imports, lazy blob fetch, and the optional AHR-carrying modes (slim VCS-delta and full snapshot) are defined in the [Cross-Machine Branch Sharing spec](../AgentHarborFS/Cross-Machine-Branch-Sharing.md). Each editor extension registers `agent-harbor://fs/...` as a handler. When a remote branch URL needs full native Git/editor/tooling behavior, the daemon should call `POST /api/v1/agentharborfs/imports` with `materializationMode: "full-ahr"` so the receiver daemon pulls the source's full snapshot-carrying AHR and returns a local real path. BranchFS protocol URIs and the default lazy import remain the fallback for virtual workspaces, lazy previews, read-only imports, and no-materialization cases.

## Protocol-backed branch filesystem research

The 2026-05-18 editor research found enough read/write virtual-filesystem precedent in every targeted editor family to make BranchFS a viable replacement for OS-level retargeting:

| Editor family                       | Existing precedent                                                                                                                                                                                                                                                                                                                                                                     | Read/write support                                                                                                                                                                                                                                                                                         | Agent Harbor conclusion                                                                                                                                                                                                                                                                                                                                              |
| ----------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| VS Code, Cursor, Windsurf, VSCodium | VS Code supports [virtual workspaces](https://code.visualstudio.com/api/extension-guides/virtual-workspaces) backed by a [`FileSystemProvider`](https://code.visualstudio.com/api/references/vscode-api#FileSystemProvider); [Remote-SSH](https://code.visualstudio.com/docs/remote/ssh) opens folders on SSH hosts and exposes normal file, terminal, extension, and debug workflows. | A `FileSystemProvider` implements `readFile`, `readDirectory`, `writeFile`, `createDirectory`, `delete`, `rename`, and watch events. Remote-SSH is also read/write because commands and extensions run on the remote host.                                                                                 | Implement `agentharborfs:` as a read/write provider for branch heads and use `vscode.openFolder` / `updateWorkspaceFolders` on `agentharborfs://branches/<id>/` for protocol workspaces. Keep real `file://` branch paths as the full-fidelity local option because virtual workspaces restrict extensions that require disk paths, terminals, tasks, and debuggers. |
| Emacs                               | [TRAMP](https://www.gnu.org/software/emacs/manual/html_node/tramp/) opens remote files/directories such as `/ssh:user@host:/path`, and Emacs's generic [file-name handler](https://www.gnu.org/software/emacs/manual/html_node/elisp/Magic-File-Names.html) system can intercept normal file primitives.                                                                               | TRAMP supports editing, saving, renaming/copying, directory access, and remote `default-directory` process execution. File-name handlers can implement `insert-file-contents`, `write-region`, `make-directory`, `delete-file`, `rename-file`, `file-attributes`, completion, and file notification hooks. | Implement an `agent-harbor:` file-name handler / TRAMP-style method. Branch heads are writable; snapshots and base revisions are read-only. Process operations may map to local branch paths or future daemon execution endpoints rather than pretending every BranchFS URI has a shell.                                                                             |
| Vim / Neovim                        | [netrw](https://neovim.io/doc/user/pi_netrw.html) supports URL-based remote reads/writes (`scp://`, `sftp://`, `ftp://`, etc.) and remote directory browsing.                                                                                                                                                                                                                          | Regular `:e URL`, `:w URL`, `BufReadCmd`, and `BufWriteCmd` paths support file reads/writes; remote directory browsers support listing, creation, deletion, rename/move, and copy.                                                                                                                         | Implement `agent-harbor://branch/<id>/...` autocmd handlers for read/write buffers plus a daemon-backed explorer. Vim has no first-class workspace object, so "focus branch" means plugin state, `:tcd` when a real path exists, and protocol buffers when it does not.                                                                                              |

This does not make virtual workspaces identical to local workspaces. The rule is:
local branch path when the user needs full tool/process parity. For remote
branches, the daemon should first try receiver-side AHR pull import with
`materializationMode: "full-ahr"` to produce that path when a full payload is
available; BranchFS protocol URI and lazy import remain the fallback when the
branch is intentionally virtual, lazily previewed, read-only, or the current
editor was not opened inside the branch. That is still a better product model
than trying to move an arbitrary editor process into a new namespace after
launch.

<a id="the-retarget-protocol"></a>

## Branch diff manifest and legacy retarget endpoint

`POST /api/v1/sessions/<task-id>/sandbox-retarget` — request `{ editor_pid: number, current_branch_id: string }`. Response: [status:retired]

```jsonc
{
  "type": "https://docs.example.com/errors/gone",
  "title": "Gone",
  "status": 410,
  "detail": "POST /api/v1/sessions/{id}/sandbox-retarget is retired. Use POST /api/v1/sessions/{id}/sandbox-diff for branch focus manifests and BranchFS provider mutation APIs for writable editor workflows.",
}
```

M52 retires `sandbox-retarget` as a supported editor endpoint. Historical
research remains in the milestone notes, but normal editor workspace switching
must not call it. The separate
`POST /api/v1/sessions/<task-id>/sandbox-diff?from=<branch-a>&to=<branch-b>`
endpoint exposes the same manifest without attempting any retarget and returns
`retarget_status: "not-requested"`.

Every editor extension consumes the same `changes` array. The mapping to editor commands is straightforward and listed in each PRD's _Graceful refresh_ section:

| change kind     | What the extension does                                                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `modified`      | Revert the open buffer (if any) at this path through the new mount; refresh SCM gutter; signal LSP `workspace/didChangeWatchedFiles` with `Changed`. |
| `added`         | No buffer to refresh; refresh file-explorer parent dir; signal LSP `Created`.                                                                        |
| `deleted`       | Close the open buffer (if any), with a stash-or-discard prompt if dirty; refresh file-explorer parent dir; signal LSP `Deleted`.                     |
| `tree-replaced` | Treat as bulk `modified` for all known-visited paths under the subtree, plus a file-explorer refresh of the subtree root.                            |

### Why an out-of-band manifest

OS-level FS notifications across the swap are inadequate as a refresh signal on every platform:

- **Linux**: `inotify` watches are inode-keyed; after a `move_mount` + `umount2(MNT_DETACH)`, existing watches either go silent (the lazy unmount defers superblock teardown so `IN_IGNORED` may never fire) or keep delivering events from the orphaned old-branch inodes. `fanotify` mount marks are torn down on unmount and do not retarget. `IN_IGNORED` is a single "watch is gone" signal, not a content diff.
- **Windows**: `ReadDirectoryChangesW` handles are bound to the NT `FILE_OBJECT` at open time, not to the DOS path. A per-process device-map swap has zero effect on existing handles; they keep delivering events for the old branch's volume. Only an actual `FSCTL_DISMOUNT_VOLUME` invalidates them, and the invalidation surfaces as I/O failure, not a per-file diff.
- **macOS**: the historical FSKit mount-swap sketches were rejected because they required AH-controlled editor startup; if that design were ever revived, `FSEvents` / `kqueue` would still provide only coarse invalidation rather than a per-file diff.

So even where the kernel emits _something_, the only response the editor could derive from it alone is "drop every watch and rescan the entire tree" — heavy on large workspaces and racy with the user's edits. AgentHarborFS already knows the exact A→B delta because it's the core of the snapshot/branch data model; emitting that diff over the daemon channel is cheap, deterministic, and lets the editor refresh surgically. Branch-window focus, multi-root folder changes, and BranchFS protocol provider refresh all consume the daemon manifest; OS-level notifications are not relied upon.

This is the same problem VS Code hits today on Docker bind mounts ([VS Code File Watcher Issues](https://github.com/microsoft/vscode/wiki/File-Watcher-Issues), [parcel-bundler/watcher#148](https://github.com/parcel-bundler/watcher/issues/148)). Their documented workaround is polling; ours is the daemon manifest.

## Opening tasks in new editor instances

In addition to the "switch the current editor to task X" gesture, every editor extension exposes an **Open Task in New Instance** action on each task row. The implementation differs by host:

- **VS Code (GUI)**: `vscode.commands.executeCommand('vscode.openFolder', Uri.file(branchPath), { forceNewWindow: true })`. Trivial and well-supported.
- **Vim / Neovim**: routed through the [AH multiplexer adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension calls the adapter's `open_window(WindowOptions { cwd: Some(branch_path), title: Some("task-<id>"), focus: true })` (or `split_pane`) and the adapter spawns the new editor pane in whichever multiplexer the user is running (tmux, screen, zellij, wezterm, kitty, iTerm2, Windows Terminal, …). The same machinery already powers `ah tui --follow <task>` panes.
- **Emacs**: same multiplexer path when Emacs is in `-nw` mode inside a multiplexer. For GUI Emacs (running its own X11/Cocoa frame), the extension calls `(make-frame)` (or, from outside the running Emacs, `emacsclient -c -e '(agent-harbor-open-task "<id>")'`). When the user runs neither under a multiplexer nor in GUI mode (rare — a bare terminal Emacs in a single terminal window), the action falls back to spawning a new OS terminal via the AH terminal-emulator adapter.

The action is always available as a button on each task row (next to the focus action) and as a command (`agentHarbor.openTaskInNewInstance` / `M-x agent-harbor-open-in-new-frame` / `:AgentHarborOpenNew`). It is the recommended path for the default branch-window model and a useful escape hatch when the user wants a side-by-side view of two tasks.

## Testing architecture

Testing the editor extensions has three layers, one shared and two per-editor. The shared layer covers the bulk of the surface area and the editor-specific layers cover only what cannot be exercised below the rendering boundary.

### Layer 1 — Headless ViewModel tests (shared across all editor surfaces) [status:proposed]

Every piece of behaviour that can be expressed without rendering lives in a ViewModel and is unit-tested headlessly. This is the same testing pattern the [WebUI](../WebUI-PRD.md) uses today (`webui/app/src/viewmodel/`); the editor extensions consume the same `webui/shared/viewmodel/` package and add their own editor-specific ViewModels alongside.

- **Shared ViewModels** — `webui/shared/viewmodel/` — model concepts that appear in every surface: `ActivityTimelineVM`, `ModifiedFilesVM`, `DraftCardVM`, `SessionListVM`, `FocusedTaskVM`, `ReplyInputVM`, `BranchFocusVM` (consumes the change manifest). Tested with Vitest. Inputs are stubbed REST/SSE event streams; outputs are observed via the ViewModel's reactive signals. No DOM, no SolidJS rendering, no editor host required.
- **Editor-specific ViewModels** — `ide-plugins/vscode/src/viewmodel/`, `viewmodel-emacs/`, `viewmodel-vim/` — model the concepts that _only_ exist in that host: e.g. VS Code's `WorkspaceFoldersVM` (Model D folder splicing logic), `SidebarSurfaceVM` (webview-vs-chat-sessions dispatch); Emacs's `SwitchModifiedBuffersVM` (the prompt/stash/keep/kill decision tree); Vim's `NewInstanceTargetVM` (which multiplexer adapter command to invoke). Same Vitest-based unit tests; the language matches the host (TypeScript for VS Code, generated TS types consumed from Emacs Lisp / Lua for the other two — see below).
- **Coverage target**: 90 %+ of the deterministic behaviour of each extension. Anything that can be reduced to "given these events, the ViewModel produces this state" lives here.
- **Run**: `just ide-test-shared` runs every ViewModel test for every editor's shared package in one pass. CI fails on any drop in coverage; PRs touching a ViewModel must update or add a corresponding test.

For the **Emacs and Vim** ports, where the runtime is Elisp / Lua and not TypeScript, the ViewModel layer is still authored in TypeScript and compiled to the host runtime via two mechanisms:

- **Schemas and state machines** are generated from a TypeScript source-of-truth into Emacs `cl-defstruct`s and Lua tables (the same pattern `@agent-harbor/rest-client`'s type generation uses today for the REST API contract).
- **Behaviour** lives in a thin TS interpreter the host language calls into (Emacs via `plz`-style JSON-RPC to a sidecar `node` or `bun` process; Neovim via `vim.system` to the same sidecar). For the tightest hot paths where IPC overhead is a problem, hand-ported Lua/Elisp equivalents are validated against the TypeScript reference by replaying the same event traces and asserting bit-identical ViewModel state.

The result is one source of truth for "what the timeline looks like after these events," one test suite, three editors.

### Layer 2 — Scenario-driven host integration tests [status:proposed]

Cover the boundary between the ViewModel and the editor host. Each editor's PRD details its own _test runner_ because the rendering surface differs (DOM for VS Code via WDIO; vt100 PTY for Vim/Emacs via the `tui-testing` crate), but the **test harness pattern is the same across all three editors and mirrors the project's [Unified E2E Test Design](../../tests/unified-e2e/Unified-E2E-Test-Design.md)**:

1. **Start the real `ah webui` daemon** as a subprocess on an ephemeral port. No mock REST surface. The daemon's PID-file location is set per-test via `XDG_DATA_HOME` so the editor extension's auto-discovery code path is exercised end-to-end.
2. **Start `LlmMockServer`** ([`crates/llm-api-proxy/`](../../crates/llm-api-proxy/)) loaded with a [scenario YAML](../Scenario-Format.md) file. The scenario file scripts every LLM response the test needs.
3. **Pass `--default-llm-provider-url`** to the daemon so all agents spawned by it talk to the mock LLM server. The rest of the agent code path is real — real ACP, real loop driver, real semantic index, real fleet, real AgentHarborFS branches.
4. **Spawn the editor** under the test runner (WDIO for VS Code, `tui-testing` PTY for Vim/Emacs) with the agent-harbor extension loaded. The extension auto-discovers the daemon via the PID file.
5. **Post one prompt** to `POST /api/v1/tasks` to kick the scenario off — the same shape the Unified E2E uses.
6. **The test then only drives the editor and asserts.** All agent activity the editor receives over SSE is the result of _real production code reacting to scripted LLM responses_ — file edits, tool calls, thoughts, plans, feedback requests, multi-milestone flows, presence-change channel routing, all of it.
7. **Page-object-style abstractions** translate the rendered surface (DOM after `switchToFrame` chain for VS Code; vt100 screen + Neovim RPC / `emacsclient -e` side-channel for Vim/Emacs) into structured assertions.

This is materially higher fidelity than a hand-rolled per-test event-injection mock: scenarios exercise the same production code path the Unified E2E exercises, including the loop driver, ACP, fleet dispatch, and communication channels. A scenario that drives a two-milestone implementation with a mid-task feedback request and a channel switch tests _literally the same code path_ the production system would run, with the LLM responses substituted.

**Shared scenario library.** Scenario YAML files live at `tests/ide-e2e/scenarios/` and are referenced by all three editor test suites. Adding a scenario benefits every editor; a scenario that catches a regression in one editor automatically guards the other two. Sample scenarios in scope for the MVP:

| Scenario                                   | What it exercises                                                                                                                           |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------- |
| `single-task-impl-then-review.yaml`        | Manager → Implementer → Coordinator → Reviewer → Supervisor pipeline; editor renders the full activity timeline + modified files.           |
| `feedback-request-immediate-response.yaml` | Supervisor issues a feedback request; user responds via the editor's reply input; supervisor incorporates the response.                     |
| `feedback-request-delayed-response.yaml`   | Same, but the test stalls before responding; verifies the editor's pending-input visual state.                                              |
| `presence-change-mid-task.yaml`            | User's active channel switches mid-task (Slack → Telegram); editor's _Notifications routed to:_ header indicator updates.                   |
| `two-milestone-with-fleet.yaml`            | Two milestones, three enrolled executors, fleet commands dispatched; editor's modified-files list spans both branches' edits.               |
| `branch-switch-with-change-manifest.yaml`  | User switches focused task; editor's graceful-refresh sequence runs against a daemon-emitted change manifest.                               |
| `cross-task-preview.yaml`                  | User opens a file from a non-focused task; editor's `agentharborfs://` provider serves the read.                                            |
| `remote-branch-import.yaml`                | User opens an `agent-harbor://fs/branch/<bid>?host=…` URL; daemon performs full-AHR materialization; editor opens the resulting mount path. |

### Layer 3 — Scenario-driven end-to-end against a real LLM (slow) [status:proposed]

The same Layer-2 scenarios re-run nightly against a real LLM endpoint (with the prompt-and-response logging suppressed in CI for privacy). This is a sanity check that the scenario YAMLs remain realistic representations of what production LLM responses look like. The test pass criteria are loosened — exact card content can vary — but structural assertions (sessions created, milestones advanced, file count) hold.

### Cross-editor shared infrastructure

- **Scenario YAML library** — `tests/ide-e2e/scenarios/` — cross-language, used by all three editor test suites.
- **Test harness scaffolding** — `tests/ide-e2e/harness/` — a Rust crate that exposes a `ScenarioHarness` (spawns daemon, mock LLM server, executors per the scenario's fleet section, posts the kickoff prompt) plus a TypeScript counterpart for the WDIO suite that drives the same harness via a small JSON-RPC wrapper. Both wrappers consume identical scenario YAML.
- **Shared page-object crate for Vim and Emacs** — `tests/ide-e2e/harness/` — see the [Vim and Emacs PRDs' testing sections](Vim-Extension-PRD.md#testing-strategy). The agent-harbor sidebar renders to a monospaced terminal grid; the visible content is identical in both editors, so the page objects that parse the grid are the same code, with per-editor `EditorHost` adapters handling the control-plane differences (`M-x` vs `:Ex`, `emacsclient -e` vs `nvim --remote-expr`).
- **Per-editor page-object code** for VS Code — `ide-plugins/vscode/test/wdio/page-objects/` — TypeScript, WDIO-bound. Cannot share with Vim/Emacs because the rendering surface differs (DOM vs grid).

Per-editor specifics — including the framework choice, the EditorHost adapter implementation, page-object catalogue, and CI integration — are documented in each editor's PRD.

## Workspace coupling: branch-first plus BranchFS protocol

The "switch to task X and the editor follows" gesture is branch-first:
AgentHarborFS exposes every branch at a distinct real path, and editors use their
native workspace concepts to present those paths. The default behavior on
every OS is therefore one window/frame/tab per branch or a multi-root workspace
containing several branch folders. This lets users launch their IDE normally
while still giving each task a coherent file explorer, SCM view, terminal CWD,
search scope, and language-server root.

Instances that are not rooted inside a branch still need useful visibility and,
for branch heads, useful editing. They get it through BranchFS protocol
providers, not through a hidden workspace retarget. VS Code opens `agentharborfs:` /
`agent-harbor:` URIs through a `FileSystemProvider`; Emacs uses a file-name
handler / TRAMP-style name; Vim/Neovim uses `agent-harbor://` buffers and a
daemon-backed explorer. Branch heads are writable when the caller has a write
capability. Snapshots, base revisions, and read-only shares are immutable.

The protocol path is also the cross-machine path. A branch imported from
another Agent Harbor daemon can be edited through the same BranchFS interface
without first requiring a host OS mount swap. The daemon owns lazy blob fetch,
content verification, write authorization, conflict detection, and branch-head
updates. When a local real mount exists and the user needs terminals/debuggers
or language tools that demand disk paths, the editor should still open the real
branch path.

OS-level live retarget is dropped as a product feature. The negative Linux
research result remains the key constraint: `setns(2)` joins namespaces for the
calling thread, and `unshare(2)` creates namespaces for the calling process;
neither API lets a privileged daemon move an arbitrary already-running IDE into
a new user or mount namespace. Code injection would still execute those
syscalls inside the target process and therefore inherits the same
single-threading, credential, and mount-propagation constraints that make
Electron/VS Code an unreliable target. Windows per-process device maps and
macOS chroot/FSKit sketches have the same product constraint: they only help
when Agent Harbor controlled editor launch from the start, which is not the
desired user model.

Live retarget of a _user-launched_ editor requires a per-process FS-view mechanism that macOS does not expose. This [M36 decision record](../../milestones/Editor-Support/Editor-Support.milestones.org) drops the chroot-wrapper sandbox launcher and keeps OS-level live retarget out of the product path. In the historical M36/M37/M38 terminology, Linux and Windows have per-process retarget primitives for Model B; macOS does not. Those Linux/Windows paths remain characterization-gated power-user modes, not BranchFS protocol providers and not the default product flow for ordinary user-launched editors. macOS has no equivalent, hence Model A only for workflows that need full local process/tool fidelity.

| OS      | Supported refocus model                                                                                                                                                                                                      | Dropped model                                                                                                              |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| Linux   | Branch windows, multi-root branch folders, and read/write BranchFS protocol providers for local or remote branch heads.                                                                                                      | Post-hoc namespace retarget of an arbitrary already-running editor; AH-launched `open_tree` / `move_mount` retarget as UX. |
| Windows | Branch windows, multi-root branch folders where supported, and read/write BranchFS protocol providers for local or remote branch heads.                                                                                      | Per-process `ProcessDeviceMap` retarget as a user-facing editor feature.                                                   |
| macOS   | Model A (window-per-task) branch windows, multi-root branch folders where supported, and read/write BranchFS protocol providers for local or remote branch heads; historical Model B live in-window retarget: Not supported. | chroot-wrapper + FSKit mount-swap or any AH-controlled editor-startup requirement for normal use.                          |

The editor extension is still responsible for editor-level refresh: flush or
stash dirty buffers, re-arm file watchers when applicable, restart language
servers when needed, and drive SCM/file-explorer refresh from the daemon
manifest or BranchFS provider events. The difference is that the backing branch
identity is carried by the URI / workspace folder, not by a mutable OS view of a
fixed path.

This affects each editor PRD slightly differently:

- The [VS Code spec](VS-Code-Extension-PRD.md) makes one branch-rooted window per task the default, treats multi-root branch workspaces as the recommended local single-window workflow, and adds a read/write `agentharborfs:` BranchFS workspace mode for local or remote branch heads. The old `single-window-live-retarget` mode is deprecated.
- The [Emacs spec](Emacs-Extension-PRD.md) and [Vim spec](Vim-Extension-PRD.md) primarily address the case where the editor is _not_ sandboxed (run directly by the user); they re-root via `default-directory` / `:tcd` when a real branch path exists and use read/write protocol file handlers for BranchFS paths when it does not.

## What this initiative deliberately does _not_ attempt

- **AgentHarborFS-internal per-process FS-view swap.** AgentHarborFS deliberately does not serve different content at the same path to different processes — see [Branch-Directory-Architecture.md §Design Philosophy](../AgentHarborFS/Branch-Directory-Architecture.md). Branches stay distinct real paths; editor previews use virtual read-only providers when a full workspace is not appropriate.
- **Retroactive retarget of arbitrary running IDEs.** No supported design attempts to inject code into an already-running user-launched editor, move it into a new namespace, or replace the meaning of its existing project path. Linux `setns` / `unshare` act on the calling thread/process, Windows device maps only help when the editor is opened through an AH-managed path, and macOS has no accepted equivalent.
- **AH-launched OS retarget as a user-facing editor mode.** The old Linux `open_tree` / `move_mount`, Windows `ProcessDeviceMap`, and macOS chroot/FSKit sketches are retained only as historical research and implementation-removal context. They are superseded by BranchFS protocol providers and branch-window/multi-root workflows.
- **Transparent migration of running processes.** A BranchFS URI can make editor file reads/writes work, but it does not move an existing terminal, debugger, LSP server process, or external build tool to a different branch. For that, open a real local branch path or start the process through an editor/daemon command bound to the desired branch.
- **A full web IDE.** Like the WebUI, these extensions integrate with the existing editor — they do not replace its core editing surface.
- **Sandboxed-cloud editor support.** The MVP targets locally installed editors. github.dev, vscode.dev, and Cursor's cloud workspaces are out of scope until a server-side companion to `ah webui` is in place.

## Related documents

- [WebUI PRD](../WebUI-PRD.md) — the canonical surface area the editor extensions mirror.
- [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) — the timeline rendering rules (theme colors, syntax highlighting, card layouts) that the editor extensions reuse where possible.
- [Agent Harbor GUI](../Agent-Harbor-GUI.md) — the daemon discovery / port-file conventions every client uses.
- [AgentHarborFS Branch-Directory Architecture](../AgentHarborFS/Branch-Directory-Architecture.md) — the filesystem model the extensions assume.
- [REST API](../REST-Service/API.md) — the daemon endpoints the extensions call.
- [Composable Branch / Agent Workflow](../Composable-Branch-Agent-Workflow.md) — how tasks map to branches.
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md) — `ah://` deep-links the extensions register as handlers.
