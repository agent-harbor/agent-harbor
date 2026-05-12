---
title: Editor Support — Overview
status: proposed
last_updated: 2026-05-11
---

# Editor Support

Agent Harbor runs many AI coding agents in parallel, each isolated in its own AgentFS branch. Most of the existing surface area for monitoring and steering those agents lives in the [WebUI](../WebUI-PRD.md) and [TUI](../TUI-PRD.md). The Editor Support initiative brings the same surface area _inside the developer's editor_, so a developer can supervise active tasks without leaving the place where they read code.

This folder contains three sibling product requirements documents — one per editor family — that share a common feature catalog and a common backend integration story, while each adapting the UI to the host editor's idioms.

## Documents

| Document                                          | Editor                                                                      | Status   |
| ------------------------------------------------- | --------------------------------------------------------------------------- | -------- |
| [VS Code Extension PRD](VS-Code-Extension-PRD.md) | VS Code, Cursor, Windsurf, VSCodium (anything that runs VS Code extensions) | proposed |
| [Emacs Extension PRD](Emacs-Extension-PRD.md)     | GNU Emacs 29+ (also Doom, Spacemacs)                                        | proposed |
| [Vim Extension PRD](Vim-Extension-PRD.md)         | Neovim 0.10+ (primary), Vim 9+ (best-effort)                                | proposed |

## Why three specs, not one

The feature set is shared but the implementation diverges sharply:

- **VS Code** is a sandboxed Chromium-based editor. The sidebar is a webview that can host SolidJS components shared verbatim with the WebUI. The hard problem is making "the rest of the editor" follow the active task's filesystem branch when the editor process is not free to chroot itself.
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
2. **Workspace coupling**: when the user focuses a task in the sidebar, the rest of the editor (file explorer, open buffers, git/SCM panel, terminal, search) reflects that task's AgentFS branch. The exact mechanism differs per editor — see each PRD's "Task-to-Workspace Coupling" section. [status:proposed]
3. **New-task entry**: a minimal task-entry form (prompt, repository, agent selection) that posts to `POST /api/v1/tasks` via the [REST Service](../REST-Service/API.md). [status:proposed]
4. **Feedback responses**: when an active task is in the "input required" state, the sidebar surfaces the request and lets the user respond in-place. [status:proposed]

## Shared architecture (the parts that don't vary)

- **REST + SSE client**. All extensions talk to the local `ah webui` daemon's REST API for task CRUD and to its SSE stream for live activity events. The TypeScript client lives in [`js-libs/rest-client`](../../../js-libs/rest-client/) and [`js-libs/sse-client`](../../../js-libs/sse-client/); the equivalent Emacs Lisp and Lua clients are scoped in their respective PRDs.
- **Daemon discovery**. Extensions discover the running `ah webui` process via the PID file documented in [Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md#pid-file-and-port-discovery), and auto-launch the daemon when absent. The same mechanism that the Electron app uses.
- **AgentFS branches as real paths**. Each task's filesystem branch is exposed at a real path under the AgentFS mount (e.g. `/mnt/agentfs/branches/<branch-id>/` on Linux, `/Volumes/AgentFS/branches/<branch-id>/` on macOS, `X:\branches\<branch-id>\` on Windows). This is the established Branch-Directory architecture described in [AgentFS-Per-process-FS-mounts.md](../AgentFS/AgentFS-Per-process-FS-mounts.md) and [Branch-Directory-Architecture.md](../AgentFS/Branch-Directory-Architecture.md). The editor extensions never need to invent a new transport; they just point the editor at the branch path.
- **Daemon-emitted change manifest**. The daemon's retarget endpoint returns a per-file diff between the outgoing and incoming branches; see [The retarget protocol](#the-retarget-protocol) below. This is the canonical refresh signal — it is _not_ derived from OS-level FS notifications, which are inadequate for this purpose (see [Why an out-of-band manifest](#why-an-out-of-band-manifest)).
- **Terminal-multiplexer adapter**. For editors that live inside a terminal (Vim, Emacs in `-nw` mode, terminal Neovim), the "open this task in a new editor instance" gesture is routed through the existing [Mux trait + AH adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension does not spawn terminals itself; it asks the AH multiplexer layer to create a window/tab/pane at the new branch path and launch the editor there.
- **Cross-machine URLs**. `agent-harbor://fs/branch/<bid>` and `agent-harbor://fs/snapshot/<sid>` URLs identify branches and snapshots with content-verifiable identifiers that work across machines. Local imports, lazy blob fetch, and the optional AHR-carrying modes (slim VCS-delta and full snapshot) are defined in the [Cross-Machine Branch Sharing spec](../AgentFS/Cross-Machine-Branch-Sharing.md). Each editor extension registers `agent-harbor://fs/...` as a handler; the daemon resolves the URL to a local mount path which the editor opens normally.

## The retarget protocol

`POST /api/v1/sessions/<task-id>/sandbox-retarget` — request `{ editor_pid: number, current_branch_id: string }`. Response (proposed shape): [status:proposed]

```jsonc
{
  "retargeted": true,
  "from_branch": "<old-id>",
  "to_branch": "<new-id>",
  "changes": [
    { "path": "src/lex/tokenizer.rs", "kind": "modified" },
    { "path": "src/lex/peekable.rs", "kind": "added" },
    { "path": "src/lex/old.rs", "kind": "deleted" },
    { "path": "tests/fixtures/", "kind": "tree-replaced" }, // optional shorthand for whole subtree
  ],
}
```

Every editor extension consumes the same `changes` array. The mapping to editor commands is straightforward and listed in each PRD's _Graceful refresh_ section:

| change kind     | What the extension does                                                                                                                              |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| `modified`      | Revert the open buffer (if any) at this path through the new mount; refresh SCM gutter; signal LSP `workspace/didChangeWatchedFiles` with `Changed`. |
| `added`         | No buffer to refresh; refresh file-explorer parent dir; signal LSP `Created`.                                                                        |
| `deleted`       | Close the open buffer (if any), with a stash-or-discard prompt if dirty; refresh file-explorer parent dir; signal LSP `Deleted`.                     |
| `tree-replaced` | Treat as bulk `modified` for all known-visited paths under the subtree, plus a file-explorer refresh of the subtree root.                            |

A separate `POST /api/v1/sessions/<task-id>/sandbox-diff?from=<branch-a>&to=<branch-b>` endpoint exposes the same manifest without performing the retarget, for the read-only cross-task preview use case.

### Why an out-of-band manifest

OS-level FS notifications across the swap are inadequate as a refresh signal on every platform:

- **Linux**: `inotify` watches are inode-keyed; after a `move_mount` + `umount2(MNT_DETACH)`, existing watches either go silent (the lazy unmount defers superblock teardown so `IN_IGNORED` may never fire) or keep delivering events from the orphaned old-branch inodes. `fanotify` mount marks are torn down on unmount and do not retarget. `IN_IGNORED` is a single "watch is gone" signal, not a content diff.
- **Windows**: `ReadDirectoryChangesW` handles are bound to the NT `FILE_OBJECT` at open time, not to the DOS path. A per-process device-map swap has zero effect on existing handles; they keep delivering events for the old branch's volume. Only an actual `FSCTL_DISMOUNT_VOLUME` invalidates them, and the invalidation surfaces as I/O failure, not a per-file diff.
- **macOS**: `FSEvents` delivers at best a single `kFSEventStreamEventFlagMount` / `Unmount` / `MustScanSubDirs` flag — the "rescan everything" hammer — and in the FSKit-XPC sub-option (2a) emits _nothing_ because the volume identity doesn't change. `kqueue EVFILT_VNODE` fires `NOTE_REVOKE` per fd, again no diff.

So even where the kernel emits _something_, the only response the editor could derive from it alone is "drop every watch and rescan the entire tree" — heavy on large workspaces, racy with the user's edits, and worst on the FSKit-XPC path where no signal fires. AgentFS already knows the exact A→B delta because it's the core of the snapshot/branch data model; emitting that diff over the daemon channel is cheap, deterministic, and lets the editor refresh surgically. This is the design used on all three platforms — the OS-level notification path is not relied upon.

This is the same problem VS Code hits today on Docker bind mounts ([VS Code File Watcher Issues](https://github.com/microsoft/vscode/wiki/File-Watcher-Issues), [parcel-bundler/watcher#148](https://github.com/parcel-bundler/watcher/issues/148)). Their documented workaround is polling; ours is the daemon manifest.

## Opening tasks in new editor instances

In addition to the "switch the current editor to task X" gesture, every editor extension exposes an **Open Task in New Instance** action on each task row. The implementation differs by host:

- **VS Code (GUI)**: `vscode.commands.executeCommand('vscode.openFolder', Uri.file(branchPath), { forceNewWindow: true })`. Trivial and well-supported.
- **Vim / Neovim**: routed through the [AH multiplexer adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension calls the adapter's `open_window(WindowOptions { cwd: Some(branch_path), title: Some("task-<id>"), focus: true })` (or `split_pane`) and the adapter spawns the new editor pane in whichever multiplexer the user is running (tmux, screen, zellij, wezterm, kitty, iTerm2, Windows Terminal, …). The same machinery already powers `ah tui --follow <task>` panes.
- **Emacs**: same multiplexer path when Emacs is in `-nw` mode inside a multiplexer. For GUI Emacs (running its own X11/Cocoa frame), the extension calls `(make-frame)` (or, from outside the running Emacs, `emacsclient -c -e '(agent-harbor-open-task "<id>")'`). When the user runs neither under a multiplexer nor in GUI mode (rare — a bare terminal Emacs in a single terminal window), the action falls back to spawning a new OS terminal via the AH terminal-emulator adapter.

The action is always available as a button on each task row (next to the focus action) and as a command (`agentHarbor.openTaskInNewInstance` / `M-x agent-harbor-open-in-new-frame` / `:AgentHarborOpenNew`). It is the recommended path for users on Model A (window-per-task) and a useful escape hatch for users on Model B (single-window live retarget) who occasionally want a side-by-side view of two tasks.

## Testing architecture

Testing the editor extensions has three layers, one shared and two per-editor. The shared layer covers the bulk of the surface area and the editor-specific layers cover only what cannot be exercised below the rendering boundary.

### Layer 1 — Headless ViewModel tests (shared across all editor surfaces) [status:proposed]

Every piece of behaviour that can be expressed without rendering lives in a ViewModel and is unit-tested headlessly. This is the same testing pattern the [WebUI](../WebUI-PRD.md) uses today (`webui/app/src/viewmodel/`); the editor extensions consume the same `webui/shared/viewmodel/` package and add their own editor-specific ViewModels alongside.

- **Shared ViewModels** — `webui/shared/viewmodel/` — model concepts that appear in every surface: `ActivityTimelineVM`, `ModifiedFilesVM`, `DraftCardVM`, `SessionListVM`, `FocusedTaskVM`, `ReplyInputVM`, `RetargetVM` (consumes the change manifest). Tested with Vitest. Inputs are stubbed REST/SSE event streams; outputs are observed via the ViewModel's reactive signals. No DOM, no SolidJS rendering, no editor host required.
- **Editor-specific ViewModels** — `ide-plugins/vscode/src/viewmodel/`, `viewmodel-emacs/`, `viewmodel-vim/` — model the concepts that _only_ exist in that host: e.g. VS Code's `WorkspaceFoldersVM` (Model D folder splicing logic), `SidebarSurfaceVM` (webview-vs-chat-sessions dispatch); Emacs's `SwitchModifiedBuffersVM` (the prompt/stash/keep/kill decision tree); Vim's `NewInstanceTargetVM` (which multiplexer adapter command to invoke). Same Vitest-based unit tests; the language matches the host (TypeScript for VS Code, generated TS types consumed from Emacs Lisp / Lua for the other two — see below).
- **Coverage target**: 90 %+ of the deterministic behaviour of each extension. Anything that can be reduced to "given these events, the ViewModel produces this state" lives here.
- **Run**: `just ide-test-shared` runs every ViewModel test for every editor's shared package in one pass. CI fails on any drop in coverage; PRs touching a ViewModel must update or add a corresponding test.

For the **Emacs and Vim** ports, where the runtime is Elisp / Lua and not TypeScript, the ViewModel layer is still authored in TypeScript and compiled to the host runtime via two mechanisms:

- **Schemas and state machines** are generated from a TypeScript source-of-truth into Emacs `cl-defstruct`s and Lua tables (the same pattern `@agent-harbor/rest-client`'s type generation uses today for the REST API contract).
- **Behaviour** lives in a thin TS interpreter the host language calls into (Emacs via `plz`-style JSON-RPC to a sidecar `node` or `bun` process; Neovim via `vim.system` to the same sidecar). For the tightest hot paths where IPC overhead is a problem, hand-ported Lua/Elisp equivalents are validated against the TypeScript reference by replaying the same event traces and asserting bit-identical ViewModel state.

The result is one source of truth for "what the timeline looks like after these events," one test suite, three editors.

### Layer 2 — Scenario-driven host integration tests [status:proposed]

Cover the boundary between the ViewModel and the editor host. Each editor's PRD details its own _test runner_ because the rendering surface differs (DOM for VS Code via WDIO; vt100 PTY for Vim/Emacs via the `tui-testing` crate), but the **test harness pattern is the same across all three editors and mirrors the project's [Unified E2E Test Design](../../../tests/unified-e2e/Unified-E2E-Test-Design.md)**:

1. **Start the real `ah webui` daemon** as a subprocess on an ephemeral port. No mock REST surface. The daemon's PID-file location is set per-test via `XDG_DATA_HOME` so the editor extension's auto-discovery code path is exercised end-to-end.
2. **Start `LlmMockServer`** ([`crates/llm-api-proxy/`](../../../crates/llm-api-proxy/)) loaded with a [scenario YAML](../Scenario-Format.md) file. The scenario file scripts every LLM response the test needs.
3. **Pass `--default-llm-provider-url`** to the daemon so all agents spawned by it talk to the mock LLM server. The rest of the agent code path is real — real ACP, real loop driver, real semantic index, real fleet, real AgentFS branches.
4. **Spawn the editor** under the test runner (WDIO for VS Code, `tui-testing` PTY for Vim/Emacs) with the agent-harbor extension loaded. The extension auto-discovers the daemon via the PID file.
5. **Post one prompt** to `POST /api/v1/tasks` to kick the scenario off — the same shape the Unified E2E uses.
6. **The test then only drives the editor and asserts.** All agent activity the editor receives over SSE is the result of _real production code reacting to scripted LLM responses_ — file edits, tool calls, thoughts, plans, feedback requests, multi-milestone flows, presence-change channel routing, all of it.
7. **Page-object-style abstractions** translate the rendered surface (DOM after `switchToFrame` chain for VS Code; vt100 screen + Neovim RPC / `emacsclient -e` side-channel for Vim/Emacs) into structured assertions.

This is materially higher fidelity than a hand-rolled per-test event-injection mock: scenarios exercise the same production code path the Unified E2E exercises, including the loop driver, ACP, fleet dispatch, and communication channels. A scenario that drives a two-milestone implementation with a mid-task feedback request and a channel switch tests _literally the same code path_ the production system would run, with the LLM responses substituted.

**Shared scenario library.** Scenario YAML files live at `tests/ide-e2e/scenarios/` and are referenced by all three editor test suites. Adding a scenario benefits every editor; a scenario that catches a regression in one editor automatically guards the other two. Sample scenarios in scope for the MVP:

| Scenario                                   | What it exercises                                                                                                                  |
| ------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------- |
| `single-task-impl-then-review.yaml`        | Manager → Implementer → Coordinator → Reviewer → Supervisor pipeline; editor renders the full activity timeline + modified files.  |
| `feedback-request-immediate-response.yaml` | Supervisor issues a feedback request; user responds via the editor's reply input; supervisor incorporates the response.            |
| `feedback-request-delayed-response.yaml`   | Same, but the test stalls before responding; verifies the editor's pending-input visual state.                                     |
| `presence-change-mid-task.yaml`            | User's active channel switches mid-task (Slack → Telegram); editor's _Notifications routed to:_ header indicator updates.          |
| `two-milestone-with-fleet.yaml`            | Two milestones, three enrolled executors, fleet commands dispatched; editor's modified-files list spans both branches' edits.      |
| `branch-switch-with-change-manifest.yaml`  | User switches focused task; editor's graceful-refresh sequence runs against a daemon-emitted change manifest.                      |
| `cross-task-preview.yaml`                  | User opens a file from a non-focused task; editor's `agentfs://` provider serves the read.                                         |
| `remote-branch-import.yaml`                | User opens an `agent-harbor://fs/branch/<bid>?host=…` URL; daemon performs the lazy import; editor opens the resulting mount path. |

### Layer 3 — Scenario-driven end-to-end against a real LLM (slow) [status:proposed]

The same Layer-2 scenarios re-run nightly against a real LLM endpoint (with the prompt-and-response logging suppressed in CI for privacy). This is a sanity check that the scenario YAMLs remain realistic representations of what production LLM responses look like. The test pass criteria are loosened — exact card content can vary — but structural assertions (sessions created, milestones advanced, file count) hold.

### Cross-editor shared infrastructure

- **Scenario YAML library** — `tests/ide-e2e/scenarios/` — cross-language, used by all three editor test suites.
- **Test harness scaffolding** — `tests/ide-e2e/harness/` — a Rust crate that exposes a `ScenarioHarness` (spawns daemon, mock LLM server, executors per the scenario's fleet section, posts the kickoff prompt) plus a TypeScript counterpart for the WDIO suite that drives the same harness via a small JSON-RPC wrapper. Both wrappers consume identical scenario YAML.
- **Shared page-object crate for Vim and Emacs** — `tests/ide-e2e/harness/` — see the [Vim and Emacs PRDs' testing sections](Vim-Extension-PRD.md#testing-strategy). The agent-harbor sidebar renders to a monospaced terminal grid; the visible content is identical in both editors, so the page objects that parse the grid are the same code, with per-editor `EditorHost` adapters handling the control-plane differences (`M-x` vs `:Ex`, `emacsclient -e` vs `nvim --remote-expr`).
- **Per-editor page-object code** for VS Code — `ide-plugins/vscode/test/wdio/page-objects/` — TypeScript, WDIO-bound. Cannot share with Vim/Emacs because the rendering surface differs (DOM vs grid).

Per-editor specifics — including the framework choice, the EditorHost adapter implementation, page-object catalogue, and CI integration — are documented in each editor's PRD.

## Workspace coupling: per-OS feasibility

The "switch to task X and the editor follows" gesture is implemented above AgentFS, at the OS sandbox layer that already isolates agent processes. Each OS has a different primitive, but **all three OSes can deliver the same UX**, and the editor-side coordination story (close stale FDs, re-arm watchers, restart LSPs) is identical across them:

| OS      | Live retarget of a running editor's `/workspace` to a different branch                                                                                                                                                                                                                                      | Required sandbox / adapter change                                                                                                                                                                                                                                                                                                                                                          |
| ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Linux   | `open_tree(2)` + `move_mount(2)` (or `nsenter` + `mount --bind`) into the editor's existing mount namespace.                                                                                                                                                                                                | None — the [existing sandbox launcher](../Sandboxing/Local-Sandboxing-on-Linux.md) already does `unshare(CLONE_NEWNS)` + `mount --make-private /`, which is the only kernel-level precondition.                                                                                                                                                                                            |
| Windows | Per-process device map via `NtSetInformationProcess(ProcessDeviceMap)`.                                                                                                                                                                                                                                     | [The launcher](../Sandboxing/Local-Sandboxing-on-Windows.md) currently uses `subst`, which is session-scoped, not per-process. Switch to the per-process device map for opt-in retargetable launches.                                                                                                                                                                                      |
| macOS   | Mount-swap at a sub-path inside the editor's chroot (chroot the editor at a _wrapper_ directory; mount the active branch's FSKit volume at a fixed sub-path; unmount + remount to retarget). Optionally combined with the FSKit extension's own "swap backing branch" XPC for branch flips without unmount. | The macOS sandbox launcher chroots at a wrapper directory `/var/sandbox/<sid>/root/` rather than at the FSKit mount itself. The [AgentFS FSKit adapter](../AgentFS/AgentFS-FsKit-Adapter.md) gains a per-branch volume mode (or the equivalent in-extension "current branch" rebind), since the current single-volume model would otherwise tie the editor to one branch for its lifetime. |

The chroot semantics question that motivates this design: on Unix, a parent's later `chroot(2)` does _not_ propagate to children that have already forked — children's root is captured per-process at fork time. Live retargeting therefore cannot be achieved by "chrooting again from the parent." Instead, all three platforms swap _under_ the editor: the path stays the same, what's mounted (or device-mapped) at that path changes.

In every case the OS-level retarget gets the kernel's _next_ path resolution onto the new branch; existing open file descriptors / handles keep pointing at the old branch's inodes/files until closed. The editor extension is responsible for the "graceful refresh" sequence — flush dirty buffers, close stale FDs, re-arm file watchers, restart language servers — and that sequence is the same on Linux, Windows, and macOS. See the VS Code spec's _Editor-level coordination_ section for the canonical recipe.

This affects each editor PRD slightly differently:

- The [VS Code spec](VS-Code-Extension-PRD.md) makes the recommended MVP "window-per-task" (because it is the simplest model and works without any sandbox changes) and offers single-window live retarget as an opt-in power-user mode, phased across Linux → Windows → macOS.
- The [Emacs spec](Emacs-Extension-PRD.md) and [Vim spec](Vim-Extension-PRD.md) primarily address the case where the editor is _not_ sandboxed (run directly by the user); they re-root via `default-directory` / `:tcd` plus buffer reload. When the editor _is_ launched inside the agent-harbor sandbox (a deployment option), the same daemon retarget API used by VS Code's Model B applies.

## What this initiative deliberately does _not_ attempt

- **AgentFS-internal per-process FS-view swap.** AgentFS deliberately does not serve different content at the same path to different processes — see [Branch-Directory-Architecture.md §Design Philosophy](../AgentFS/Branch-Directory-Architecture.md). All retargeting in these specs happens _above_ AgentFS — at the OS mount, FSKit-volume, or device-map layer.
- **External chroot retarget.** No Unix system exposes a `chroot_pid()` syscall and chroot is not inherited from a parent's later chroot call by already-forked children. The macOS approach therefore swaps the mount _under_ the editor's existing chroot, not the chroot itself.
- **Transparent migration of open file descriptors.** On every platform, FDs the editor has already opened keep pointing at the old branch's files. The editor extension must close them before (or immediately after) the OS-level swap; writes through stale FDs go to the old branch.
- **A full web IDE.** Like the WebUI, these extensions integrate with the existing editor — they do not replace its core editing surface.
- **Sandboxed-cloud editor support.** The MVP targets locally installed editors. github.dev, vscode.dev, and Cursor's cloud workspaces are out of scope until a server-side companion to `ah webui` is in place.

## Related documents

- [WebUI PRD](../WebUI-PRD.md) — the canonical surface area the editor extensions mirror.
- [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) — the timeline rendering rules (theme colors, syntax highlighting, card layouts) that the editor extensions reuse where possible.
- [Agent Harbor GUI](../Agent-Harbor-GUI.md) — the daemon discovery / port-file conventions every client uses.
- [AgentFS Branch-Directory Architecture](../AgentFS/Branch-Directory-Architecture.md) — the filesystem model the extensions assume.
- [REST API](../REST-Service/API.md) — the daemon endpoints the extensions call.
- [Composable Branch / Agent Workflow](../Composable-Branch-Agent-Workflow.md) — how tasks map to branches.
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md) — `ah://` deep-links the extensions register as handlers.
