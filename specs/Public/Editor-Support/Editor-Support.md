---
title: Editor Support — Overview
status: proposed
last_updated: 2026-05-18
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

- **VS Code** is a sandboxed Chromium-based editor. The sidebar is a webview that can host SolidJS components shared verbatim with the WebUI. The hard problem is coordinating one branch-rooted window per task, multi-root branch workspaces, and read-only virtual previews without assuming an arbitrary already-running VS Code process can be retargeted after launch.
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
2. **Workspace coupling**: when the user focuses a task in the sidebar, the editor either opens/focuses the window rooted at that task's branch, adds/focuses that branch as a workspace folder, or opens a read-only virtual preview for individual files. Live in-place retargeting is only for editor processes Agent Harbor launched in a retarget-capable sandbox. The exact mechanism differs per editor — see each PRD's "Task-to-Workspace Coupling" section. [status:proposed]
3. **New-task entry**: a minimal task-entry form (prompt, repository, agent selection) that posts to `POST /api/v1/tasks` via the [REST Service](../REST-Service/API.md). [status:proposed]
4. **Feedback responses**: when an active task is in the "input required" state, the sidebar surfaces the request and lets the user respond in-place. [status:proposed]

## Shared architecture (the parts that don't vary)

- **REST + SSE client**. All extensions talk to the local `ah webui` daemon's REST API for task CRUD and to its SSE stream for live activity events. The TypeScript client lives in [`js-libs/rest-client`](../../../js-libs/rest-client/) and [`js-libs/sse-client`](../../../js-libs/sse-client/); the equivalent Emacs Lisp and Lua clients are scoped in their respective PRDs.
- **Daemon discovery**. Extensions discover the running `ah webui` process via the PID file documented in [Agent-Harbor-GUI.md](../Agent-Harbor-GUI.md#pid-file-and-port-discovery), and auto-launch the daemon when absent. The same mechanism that the Electron app uses.
- **AgentFS branches as real paths**. Each task's filesystem branch is exposed at a real path under the AgentFS mount (e.g. `/mnt/agentfs/branches/<branch-id>/` on Linux, `/Volumes/AgentFS/branches/<branch-id>/` on macOS, `X:\branches\<branch-id>\` on Windows). This is the established Branch-Directory architecture described in [AgentFS-Per-process-FS-mounts.md](../AgentFS/AgentFS-Per-process-FS-mounts.md) and [Branch-Directory-Architecture.md](../AgentFS/Branch-Directory-Architecture.md). The primary editing model is to point an editor window, frame, tab, or workspace folder at one of these real branch paths.
- **Editor virtual branch views**. Editors also expose read-only views of non-focused branches through their host-native virtual-file mechanisms: VS Code `FileSystemProvider` URIs, Emacs file-name handlers / TRAMP-style virtual names or daemon-backed read-only buffers, and Vim/Neovim scratch buffers with `agent-harbor://` names. These providers are for previews, diffs, snapshots, and remote branches from an instance that is not launched inside the branch. They are not primary workspaces because terminals, debuggers, file watchers, and many language tools require ordinary filesystem paths.
- **Daemon-emitted change manifest**. The daemon's `sandbox-diff` endpoint and the retarget-capable `sandbox-retarget` endpoint return a per-file diff between the outgoing and incoming branches; see [The retarget protocol](#the-retarget-protocol) below. This is the canonical refresh signal — it is _not_ derived from OS-level FS notifications, which are inadequate for this purpose (see [Why an out-of-band manifest](#why-an-out-of-band-manifest)).
- **Terminal-multiplexer adapter**. For editors that live inside a terminal (Vim, Emacs in `-nw` mode, terminal Neovim), the "open this task in a new editor instance" gesture is routed through the existing [Mux trait + AH adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension does not spawn terminals itself; it asks the AH multiplexer layer to create a window/tab/pane at the new branch path and launch the editor there.
- **Cross-machine URLs**. `agent-harbor://fs/branch/<bid>` and `agent-harbor://fs/snapshot/<sid>` URLs identify branches and snapshots with content-verifiable identifiers that work across machines. Local imports, lazy blob fetch, and the optional AHR-carrying modes (slim VCS-delta and full snapshot) are defined in the [Cross-Machine Branch Sharing spec](../AgentFS/Cross-Machine-Branch-Sharing.md). Each editor extension registers `agent-harbor://fs/...` as a handler; the daemon resolves the URL to a local mount path which the editor opens normally.

## The retarget protocol

`POST /api/v1/sessions/<task-id>/sandbox-retarget` — request `{ editor_pid: number, current_branch_id: string }`. Response shape: [status:implemented]

```jsonc
{
  "from_branch": "<old-id>",
  "to_branch": "<new-id>",
  "retargeted": false,
  "retarget_status": "manifest-only",
  "retarget_message": "Change manifest computed; OS-level editor retarget is not implemented in this build and remains probe-gated.",
  "changes": [
    { "path": "src/lex/tokenizer.rs", "kind": "modified" },
    { "path": "src/lex/peekable.rs", "kind": "added" },
    { "path": "src/lex/old.rs", "kind": "deleted" },
    { "path": "tests/fixtures/", "kind": "tree-replaced" }, // optional shorthand for whole subtree
  ],
}
```

M3 implements manifest computation. `sandbox-retarget` is only a live
OS-level action for a registered editor process that Agent Harbor launched in a
retarget-capable sandbox. Ordinary user-launched editors should use
`sandbox-diff`, branch-window focus, multi-root branch folders, or virtual
read-only previews instead. Current servers truthfully return `retargeted:
false` with `retarget_status: "manifest-only"` unless a retargetable launch,
privilege, namespace, kernel, and path precondition all pass. M34 keeps the
Linux prototype behind `AH_ENABLE_LINUX_SANDBOX_RETARGET=1`; missing
preconditions return `retarget_status: "blocked"` with an exact
`retarget_message`. The Linux characterization report is
[AgentFS/Retarget-Behavior-Linux.md](../AgentFS/Retarget-Behavior-Linux.md).
The separate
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
- **macOS**: Model B is not supported. The historical FSKit mount-swap sketches were rejected because they required AH-controlled editor startup; if that design were ever revived, `FSEvents` / `kqueue` would still provide only coarse invalidation rather than a per-file diff.

So even where the kernel emits _something_, the only response the editor could derive from it alone is "drop every watch and rescan the entire tree" — heavy on large workspaces and racy with the user's edits. AgentFS already knows the exact A→B delta because it's the core of the snapshot/branch data model; emitting that diff over the daemon channel is cheap, deterministic, and lets the editor refresh surgically. Retarget-capable Model B, branch-window focus, multi-root folder changes, and virtual-preview refresh all consume the daemon manifest; OS-level notifications are not relied upon.

This is the same problem VS Code hits today on Docker bind mounts ([VS Code File Watcher Issues](https://github.com/microsoft/vscode/wiki/File-Watcher-Issues), [parcel-bundler/watcher#148](https://github.com/parcel-bundler/watcher/issues/148)). Their documented workaround is polling; ours is the daemon manifest.

## Opening tasks in new editor instances

In addition to the "switch the current editor to task X" gesture, every editor extension exposes an **Open Task in New Instance** action on each task row. The implementation differs by host:

- **VS Code (GUI)**: `vscode.commands.executeCommand('vscode.openFolder', Uri.file(branchPath), { forceNewWindow: true })`. Trivial and well-supported.
- **Vim / Neovim**: routed through the [AH multiplexer adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md). The extension calls the adapter's `open_window(WindowOptions { cwd: Some(branch_path), title: Some("task-<id>"), focus: true })` (or `split_pane`) and the adapter spawns the new editor pane in whichever multiplexer the user is running (tmux, screen, zellij, wezterm, kitty, iTerm2, Windows Terminal, …). The same machinery already powers `ah tui --follow <task>` panes.
- **Emacs**: same multiplexer path when Emacs is in `-nw` mode inside a multiplexer. For GUI Emacs (running its own X11/Cocoa frame), the extension calls `(make-frame)` (or, from outside the running Emacs, `emacsclient -c -e '(agent-harbor-open-task "<id>")'`). When the user runs neither under a multiplexer nor in GUI mode (rare — a bare terminal Emacs in a single terminal window), the action falls back to spawning a new OS terminal via the AH terminal-emulator adapter.

The action is always available as a button on each task row (next to the focus action) and as a command (`agentHarbor.openTaskInNewInstance` / `M-x agent-harbor-open-in-new-frame` / `:AgentHarborOpenNew`). It is the recommended path for the default branch-window model and a useful escape hatch for retarget-capable sandbox windows that occasionally need a side-by-side view of two tasks.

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

## Workspace coupling: branch-first model

The "switch to task X and the editor follows" gesture is branch-first:
AgentFS exposes every branch at a distinct real path, and editors use their
native workspace concepts to present those paths. The default behavior on
every OS is therefore one window/frame/tab per branch or a multi-root workspace
containing several branch folders. This lets users launch their IDE normally
while still giving each task a coherent file explorer, SCM view, terminal CWD,
search scope, and language-server root.

Instances that are not rooted inside a branch still need useful visibility
into other branches. They get it through virtual preview providers, not through
a hidden workspace retarget. VS Code opens `agentfs:` / `agent-harbor:` URIs
through a `FileSystemProvider`; Emacs uses file-name handlers or daemon-backed
read-only buffers; Vim/Neovim uses read-only scratch buffers with stable
`agent-harbor://` names. These previews are intentionally read-only by default
and are suited to timeline cards, diffs, snapshots, and remote branches. When
the user wants a full editing environment, the editor opens or focuses the real
branch path.

Live in-place retarget is a separate, optional power-user path. It is only
valid for editor processes Agent Harbor launched with retargetable startup
preconditions. The Linux research result is the critical constraint:
`setns(2)` joins namespaces for the calling thread, and `unshare(2)` creates
namespaces for the calling process; neither API lets a privileged daemon move
an arbitrary already-running IDE into a new user or mount namespace. Code
injection would still execute those syscalls inside the target process and
therefore inherits the same single-threading, credential, and mount-propagation
constraints that make Electron/VS Code an unreliable target. Windows
per-process device maps and macOS chroot/FSKit sketches have the same product
constraint: if the editor was not opened through an AH-managed branch path, the
system must not promise transparent in-window retarget.

| OS      | User-launched editor model                                                                                            | AH-launched retarget-capable model                                                                                                                                        |
| ------- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linux   | Branch windows, multi-root branch folders, and virtual previews. No post-hoc namespace move.                          | Probe-gated `open_tree(2)` + `move_mount(2)` only when the editor was launched in an AH-managed user + mount namespace with the daemon holding the required capabilities. |
| Windows | Branch windows, multi-root branch folders, and virtual previews. No product promise to mutate arbitrary running IDEs. | Possible once the Windows launcher creates and owns a per-process `ProcessDeviceMap` for the editor and child-process propagation is characterized.                       |
| macOS   | Branch windows, multi-root branch folders where the editor supports them, and virtual previews.                       | Not supported. The old chroot-wrapper + FSKit mount-swap path required AH-controlled editor startup and is rejected as a user requirement.                                |

In the retarget-capable path, the OS-level retarget only affects the kernel's
_next_ path resolution; existing open file descriptors / handles keep pointing
at the old branch's inodes/files until closed. The editor extension is still
responsible for the graceful-refresh sequence: flush or stash dirty buffers,
close stale FDs, re-arm file watchers, restart language servers, and drive
SCM/file-explorer refresh from the daemon manifest. See the VS Code spec's
_Editor-level coordination_ section for the canonical recipe.

This affects each editor PRD slightly differently:

- The [VS Code spec](VS-Code-Extension-PRD.md) makes one branch-rooted window per task the default, treats multi-root branch workspaces as the recommended single-window workflow for ordinary user-launched VS Code, and keeps live retarget only for AH-launched retarget-capable sandbox windows.
- The [Emacs spec](Emacs-Extension-PRD.md) and [Vim spec](Vim-Extension-PRD.md) primarily address the case where the editor is _not_ sandboxed (run directly by the user); they re-root via `default-directory` / `:tcd` plus buffer reload and use virtual read-only buffers for cross-branch preview. When the editor _is_ launched inside an AH retarget-capable sandbox, the same daemon retarget API used by VS Code's Model B applies. This sandboxed-mode option is not available on macOS.

## What this initiative deliberately does _not_ attempt

- **AgentFS-internal per-process FS-view swap.** AgentFS deliberately does not serve different content at the same path to different processes — see [Branch-Directory-Architecture.md §Design Philosophy](../AgentFS/Branch-Directory-Architecture.md). Branches stay distinct real paths; editor previews use virtual read-only providers when a full workspace is not appropriate.
- **Retroactive retarget of arbitrary running IDEs.** No supported design attempts to inject code into an already-running user-launched editor, move it into a new namespace, or replace the meaning of its existing project path. Linux `setns` / `unshare` act on the calling thread/process, Windows device maps only help when the editor is opened through an AH-managed path, and macOS has no accepted equivalent.
- **macOS Model B with AH-controlled IDE startup.** Previously this spec sketched a chroot-wrapper + FSKit-volume-swap approach (sub-options [2a] and [2b]) that would let AH retarget the editor's `/workspace` mount. It worked only if AH launched the editor (chroot is set at fork-exec). We've decided we don't want to require that; users on macOS launch their editor normally and use branch windows, multi-root workspaces where available, and virtual previews.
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
