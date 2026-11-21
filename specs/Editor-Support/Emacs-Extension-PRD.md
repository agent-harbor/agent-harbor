---
title: Emacs Extension — Product Requirements and UI Specification
status: proposed
last_updated: 2026-05-18
---

# Emacs Extension PRD

## Summary

An Emacs package (`agent-harbor.el`) that surfaces Agent Harbor's task management and live agent-activity views inside Emacs, in a dedicated side window that mirrors the feature set of the [VS Code extension](VS-Code-Extension-PRD.md) and the [WebUI Task Details page](../WebUI-PRD.md). Selecting an active task in the side window re-roots the current Emacs frame (Dired, `project.el`, Magit, `compilation-mode`, etc.) onto that task's AgentHarborFS branch when a real branch path exists, or onto a BranchFS virtual filename when the branch is remote or intentionally virtual.

Unlike the VS Code variant — which has to work around Chromium-sandbox and extension-host lifecycle constraints — Emacs has full process and filesystem access for branch-rooted work. The webview boundary disappears, task switching is ordinary Elisp frame re-rooting, and cross-branch/remote BranchFS access uses Emacs file-name handlers in the same spirit as TRAMP. Branch heads are writable when the daemon grants write capability; snapshots and base revisions remain read-only.

## Goals

- An Emacs user can run, monitor, and steer Agent Harbor tasks without leaving Emacs. [status:proposed]
- The side window's content is the same activity-timeline vocabulary the WebUI and VS Code extension use — same card types, same statuses, same theme semantics. [status:proposed]
- Switching the focused task transparently re-roots `project.el`, Dired, Magit, and any open buffers in the current Emacs frame to the new task's AgentHarborFS branch path. [status:proposed]
- Works against a locally running `ah webui` daemon on macOS and Linux; Windows is best-effort. [status:proposed]
- Plays nice with Doom Emacs, Spacemacs, and vanilla Emacs 29+; no hard dependency on any framework. [status:proposed]

## Non-Goals

- Reimplementing Magit or `vc-mode` for AgentHarborFS — the extension leans on those, not against them. [status:proposed]
- A graphical canvas: rendering uses ordinary fontified text buffers, overlays, and text properties. No SVG, no images beyond what `image-mode` already supports. [status:proposed]
- Authenticating to remote Agent Harbor clusters in the MVP. [status:proposed]
- Replacing Emacs's task entry / minibuffer flows with a custom widget toolkit. The task-entry UI uses a TUI-style buffer with field navigation, the same idiom Magit transient pop-ups use. [status:proposed]

## Related Documents

- [Editor Support Overview](Editor-Support.md) — shared feature set across editor families.
- [VS Code Extension PRD](VS-Code-Extension-PRD.md) — the sibling spec; this PRD references it for shared design rationale rather than restating it.
- [WebUI PRD](../WebUI-PRD.md) and [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) — the surface mirrored.
- [AgentHarborFS Branch-Directory Architecture](../AgentHarborFS/Branch-Directory-Architecture.md).
- [REST API](../REST-Service/API.md).
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md) — `emacsclient` handler registration.
- [Agent Harbor GUI](../Agent-Harbor-GUI.md) — daemon discovery convention.

## Audience

Same as the VS Code PRD: Engineering Operator, Reviewer, Project Owner. With the additional implicit assumption that the user is comfortable with the Emacs model (windows, buffers, frames; the `C-x`/`C-c` mnemonic prefix space).

## Key Use Cases

1. `M-x agent-harbor` opens the _Agent Harbor_ side window in the current frame, showing the New Task affordance, the Active Tasks accordion, and the activity timeline for whichever task is focused. [status:proposed]
2. From any buffer, `C-c h n` ("agent-harbor New") launches the task-entry buffer in a side window; submitting it creates a task and (optionally) re-roots the frame to it. [status:proposed]
3. Selecting a task in the accordion flips the frame to that task's branch: `default-directory` updates, `project-current` resolves to the new path, Dired buffers refresh, Magit status refreshes, and any visiting buffers whose file path is under the _new_ branch's tree are silently reloaded (with `M-x agent-harbor-stash-on-switch` configurable behaviour for buffers with unsaved changes). [status:proposed]
4. Replying to an agent question uses an Emacs `recursive-edit` minibuffer / popup buffer; voice input is supported on platforms where the daemon's transcription pipeline is reachable. [status:proposed]
5. `org-link`-style links like `[[ah:task/<id>][My task]]` are clickable and open the corresponding task in the side window. [status:proposed]

## UI Layout

Emacs has no native widget toolkit for sidebars; the package builds one out of a dedicated side-window buffer and `magit-section`-style hierarchical sections.

### The side window [status:proposed]

A dedicated side window is created via `display-buffer-in-side-window` with `side: right`, `slot: 0`, `window-width: 0.30` (configurable). The buffer name is `*Agent Harbor*` and is governed by a major mode `agent-harbor-mode` (derived from `magit-section-mode`).

```
┌──────────── (current task buffers) ──┬──── *Agent Harbor* (right side) ───┐
│                                       │                                     │
│  src/lex/tokenizer.rs                 │  ⊕ New Task              [C-c h n] │
│  ─────────────────────────────────    │  ───────────────────────────────── │
│  use std::iter::Peekable;             │  ▾ Active Tasks (12)      [filter] │
│  …                                    │   ● task-A · OIDC … needs input!   │
│                                       │   ● task-B · Parser refactor       │
│                                       │   ● task-C · Bench …               │
│                                       │   …                                 │
│                                       │  ───────────────────────────────── │
│                                       │  task-B · Parser refactor          │
│                                       │  3 agents · Stream: implementer ▾  │
│                                       │  ───────────────────────────────── │
│                                       │  ● thought  Reading tokenizer.rs   │
│                                       │  ● read     src/lex/tokenizer.rs   │
│                                       │  ● ran      cargo test -p lex      │
│                                       │  ● edited   src/lex/tokenizer.rs   │
│                                       │  ● user     Use the simpler …      │
│                                       │  …                                 │
│                                       │  ───────────────────────────────── │
│                                       │  Reply: type…                      │
│                                       │                                     │
└───────────────────────────────────────┴─────────────────────────────────────┘
```

### Header [status:proposed]

- Top line: clickable `⊕ New Task` text button (`button.el`) with a binding hint. `RET` on the button (or `C-c h n` from anywhere) opens the task-entry buffer.
- Below the New Task line: a faint horizontal rule (a text-propertied line of `box-drawing` characters).

### Active Tasks accordion [status:proposed]

Built with `magit-section`. The top-level section header reads `▾ Active Tasks (N)` or `▸ Active Tasks (N)`; `TAB` toggles. When collapsed, the header line acts as a dropdown: `M-RET` on it (or `mouse-2`) opens a `completing-read` popup of all active tasks.

Each task row is a `magit-section`:

- Leading status glyph: `●` running, `◐` waiting on input (face `agent-harbor-waiting`), `✓` completed, `✗` failed, `·` queued/paused. Glyphs are text-propertied with the same semantic faces the WebUI ViewModels expose.
- Task title (single line, truncated). Hovering shows the full title in a `tooltip-show` overlay.
- Inline badges: `needs input!` (face `agent-harbor-needs-input`), `merged`, etc.

Keybindings on a task row (set via `keymap` text property):

- `RET` — focus this task in the timeline and re-root the frame.
- `o` — open this task in a _new instance_, do not touch the current frame. The "new instance" target is chosen by `agent-harbor-new-instance-target` (default `auto`): in GUI Emacs, `make-frame` is called with `default-directory` set to the branch path and `agent-harbor` is invoked in it; in terminal Emacs running under a multiplexer, the action routes through the [AH multiplexer adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md) to spawn a new pane/tab/window with `emacsclient -t` (or `emacs -nw`) rooted at the branch; in a bare terminal, the AH terminal-emulator adapter spawns a new OS terminal window. The command `agent-harbor-open-in-new-instance` is bound to `C-c h O` by default.
- `g r` — refresh the daemon's view of this task.
- `D` — open the task's branch in a Dired buffer (without switching focus).
- `R` — resume the task's stopped or interrupted session (`agent-harbor-sidebar-resume-session`, `POST /api/v1/sessions/{id}/resume`); refused with a `user-error` and no request when the task has no resumable session. A stopped or interrupted task's status is written in `agent-harbor-status-stopped` / `agent-harbor-status-interrupted`, not the failure face `agent-harbor-status-failed`, followed by `(resumable)` ([Editor-Support.md](Editor-Support.md), shared feature 3). [status:implemented]

### Focused-task header [status:proposed]

A `magit-section` of its own:

- Title line: full task title.
- Sub-line: `N agents running · Stream: <session-name> ▾`. The stream picker is a clickable text button that opens a `completing-read` of the task's sessions.
- Action line: `[Open WebUI]  [Open Diff Browser]  [Open Agent Shell]` — clickable text buttons.

### Activity timeline [status:proposed]

A series of `magit-section`s, one per activity card. Each card:

- Type glyph + label (`thought`, `read`, `ran`, `edited`, `plan`, `user`, `llm_request`, `completed`) with the same color mapping the [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) defines, translated to Emacs faces in `agent-harbor-faces.el`.
- Compact one-line summary by default; `TAB` expands the card to its full content (full prompt, full file path, full command output up to a configurable cap).
- For `edited` cards: `RET` opens an Ediff session between the file's content at the task's base and its current state on the branch. `=` opens the file directly.
- For `ran` cards: `RET` opens the command's output in a dedicated buffer in a bottom window.

Keybindings:

- `n` / `p` — move to next/previous card.
- `n M-n` / `M-p` — move to next/previous card _of the same type_.
- `j` — jump to the latest card.
- `f` — toggle auto-follow (whether new cards scroll the timeline).
- `/` — incremental search within visible cards (consumer.el-style).

### Reply input [status:proposed]

A two-line minibuffer-like overlay pinned to the bottom of the side window, rendered as a text-propertied buffer region. When the focused task accepts input, the overlay is active; pressing `C-c C-c` submits, `C-c C-k` cancels. For multi-line replies, `M-RET` opens a dedicated `*Agent Harbor Reply*` popup buffer for composition (the same pattern Magit uses for commit messages).

Voice input modes (`click-to-talk`, `hold-to-talk`, `always-on`) are exposed via `M-x agent-harbor-voice-toggle`. They require an external recording binary (configurable, default `sox` or `arecord` on Linux, `rec` on macOS) plus the daemon's transcription endpoint. The transcript returns as a read-back in the reply window, corrections marked, and is sent only on `C-c C-c` or a spoken OK; the ASR prompt and the anchors come from the visible windows' text and point ([Voice Read-Back](../Voice-Read-Back.md)). (Approved 2026-11-21 by Zahary Karadjov.) [status:proposed]

## Task Entry Flow [status:proposed]

`C-c h n` (or the `⊕ New Task` button) opens a `*Agent Harbor: New Task*` buffer in a side window (`side: bottom`, `slot: 0`, `window-height: 0.40`). The buffer is governed by `agent-harbor-task-entry-mode` and uses Magit’s transient-popup field-navigation idiom:

```
Repository:    [my-org/my-repo                                   ]
Base branch:   [main                                             ]
Agents:        [+1 claude  +1 codex                              ]
Runtime:       [local-agentharborfs                                    ]
Delivery:      [pull-request                                     ]
Open in this frame after creating?  [x] yes
─────────────────────────────────────────────────────────────────
Prompt:
─────────────────────────────────────────────────────────────────

(type here)


─────────────────────────────────────────────────────────────────
  [C-c C-c Start]   [C-c C-s Save Draft]   [C-c C-k Cancel]
```

- Field navigation: `TAB` / `S-TAB` moves between editable fields.
- The _Repository_ field defaults to `(project-root (project-current))` of the buffer that was current when the user invoked the command; the daemon translates the path to a known repository handle.
- Agents are added/removed with `+` and `-` keys when point is in the Agents field.
- _Save Draft_ posts to `POST /api/v1/drafts`; _Start_ posts to `POST /api/v1/tasks`. Same endpoints the WebUI consumes.

## External-Editor Task Prompt Mode [status:implemented]

A second, independent entry path: the user runs `ah task create` (or `ah plan`)
in a terminal with no `--prompt`, and `ah` launches `$EDITOR` on a scratch file.
Unlike the task-entry buffer above, Emacs here is a _sub-process of `ah`_ and the
prompt is plain text in a file, not a REST payload.

`agent-harbor-task-prompt-mode` (in `agent-harbor-task-prompt.el`) activates on
that file through an `auto-mode-alist` entry matching the
[Editor scratch-file contract](../CLI/task.md#editor-scratch-file-contract):

```text
<tmp>/agent-harbor/ah-task-prompt-<pid>-<nonce>.ahtask
<tmp>/agent-harbor/ah-plan-prompt-<pid>-<nonce>.ahplan
```

The regexp ties the basename prefix to the extension in one alternation, so a
user's own `notes.ahtask` and a mismatched `ah-task-prompt-1-x.ahplan` are both
left alone.

### Completions

The mode offers completion on the same trigger symbols as the TUI dashboard's
prompt textarea — `/` and `~` for filesystem paths, `@` for workspace files —
and it does **not** compute the candidates itself. A
`completion-at-point-functions` entry shells out to
[`ah autocomplete --json`](../CLI/completion.md#ah-autocomplete), which is the
single authority for both the token rules (where a trigger counts, and what span
a candidate replaces) and the candidate vocabulary. Keeping that in the `ah`
binary is what stops this mode from drifting away from the dashboard.

- A cheap buffer-local pre-check (does the token at point start with a trigger,
  at a token boundary?) decides whether to spawn `ah` at all, so typing prose
  costs nothing. The _replacement span_ still comes from `ah`'s `tokenStart` /
  `tokenEnd`, so the two surfaces cannot disagree about it.
- `ah`'s answers are cached per (line, cursor), because
  `completion-at-point-functions` is called several times per completion attempt
  and again by `company`/`corfu` front-ends.
- The subprocess runs with `default-directory` bound to `AH_PROMPT_WORKSPACE`.
  The buffer's own directory is the temp directory and would resolve `@` against
  the wrong tree.
- Candidates are already filtered and ranked by `ah`, so they generally do not
  share a literal prefix with the typed text (`@edi` matches
  `crates/ah-core/src/editor.rs`). Emacs's built-in completion styles would
  discard every one of them, so the mode registers a pass-through style in
  `completion-styles-alist` and scopes it to its own completion category via a
  buffer-local `completion-category-overrides`. The style inserts a sole match
  and leaves an ambiguous token untouched, like every other style.
- The backtick command palette is deliberately not offered: it is a
  dashboard-only surface.

### Keys

| Key       | Command                             | Effect                                                           |
| --------- | ----------------------------------- | ---------------------------------------------------------------- |
| `TAB`     | `agent-harbor-task-prompt-complete` | Complete the trigger token at point, or indent when none active. |
| `C-c C-c` | `agent-harbor-task-prompt-finish`   | Save and hand control back to `ah`.                              |
| `C-c C-k` | `agent-harbor-task-prompt-abort`    | Empty the buffer, save, and exit — `ah`'s documented abort.      |

Handing control back uses `server-edit` when the buffer belongs to an
`emacsclient` request and `save-buffers-kill-terminal` otherwise, so the mode
works both for `EDITOR=emacs` and `EDITOR=emacsclient`.

`comment-start` is set to a hash followed by a space, matching the hint block
`ah` writes and strips.

## Architecture

```
┌─────────────────── Emacs frame ────────────────────┐
│                                                     │
│  *Agent Harbor* side window                         │
│   ─ magit-section UI                                │
│   ─ subscribes to event broker (in-process)         │
│                                                     │
│  Other buffers (Dired, Magit, code buffers, …)     │
│                                                     │
│  ┌───────── Background processes (Elisp) ─────────┐ │
│  │  REST client  (url.el + plz.el)                │ │
│  │  SSE client   (curl --no-buffer subprocess)    │ │
│  │  Daemon discovery  (PID file read)             │ │
│  │  Event broker      (dispatches SSE → buffers)  │ │
│  └───────────────────────────────────────────────┘ │
└────────────────────────────────────────────────────┘
                       │
                       ▼ HTTP + SSE on loopback
              ┌────────────────┐
              │  ah webui      │
              │  daemon        │
              └────────────────┘
```

### Module layout [status:proposed]

All paths below are relative to the package root at =ide-plugins/emacs/= (see [Repository-Layout.md](../Repository-Layout.md)).

```
ide-plugins/emacs/
├── agent-harbor.el                       ; entry point, autoloads
├── agent-harbor-daemon.el                ; PID-file discovery + auto-launch
├── agent-harbor-rest.el                  ; REST client (uses plz.el)
├── agent-harbor-sse.el                   ; SSE client (uses curl subprocess + filter)
├── agent-harbor-events.el                ; in-process event broker
├── agent-harbor-models.el                ; cl-defstruct for Task, Session, Activity*  (codegen'd from viewmodel-src/)
├── agent-harbor-sidebar.el               ; *Agent Harbor* side window + sections
├── agent-harbor-timeline.el              ; activity card rendering
├── agent-harbor-task-entry.el            ; new-task and draft buffer
├── agent-harbor-task-prompt.el           ; $EDITOR task/plan prompt mode + completion
├── agent-harbor-reply.el                 ; reply input overlay
├── agent-harbor-workspace.el             ; frame re-rooting, project.el integration
├── agent-harbor-branchfs.el              ; BranchFS file-name handler / TRAMP-style method
├── agent-harbor-scm.el                   ; Magit/vc integration for AgentHarborFS branches
├── agent-harbor-mux.el                   ; multiplexer dispatch: tmux/zellij/wezterm/kitty/iTerm2/screen/Windows-Terminal
├── agent-harbor-uri.el                   ; ah:// link handling
├── agent-harbor-voice.el                 ; voice-input (optional)
├── agent-harbor-faces.el                 ; theme-mapped faces
│
├── viewmodel-src/                        ; TypeScript source for Emacs-specific ViewModels (Vitest-tested)
└── src-generated/                        ; cl-defstructs emitted by ide-plugins/shared/codegen
```

### REST client [status:proposed]

Built on [`plz.el`](https://github.com/alphapapa/plz.el) (preferred for its `curl` backend and JSON support). All endpoints from [`@agent-harbor/rest-client`](../../js-libs/rest-client/) re-implemented as Elisp wrappers. Types are `cl-defstruct`s mirroring the REST schema.

### SSE client [status:proposed]

Emacs's `url-retrieve` does not handle SSE well (buffer-output model is wrong for streaming). The package runs `curl --no-buffer -N -H "Accept: text/event-stream" <url>` as a subprocess and attaches a _process filter_ that parses lines into events and dispatches them through the in-process event broker. Reconnection uses the same exponential-backoff rules as the TypeScript SSE client. Cleanup tied to buffer-kill hooks for the side window.

### Daemon discovery [status:proposed]

Reads the PID file from the platform-specific location ([Agent-Harbor-GUI.md §PID File and Port Discovery](../Agent-Harbor-GUI.md#pid-file-and-port-discovery)). Verifies the process is alive (`signal-process pid 0`) and the recorded port responds. If the daemon is absent and `agent-harbor-auto-start-daemon` is non-`nil`, launches `ah webui --background` via `start-process` and watches for the PID file to appear (polling with `run-with-timer`, 250 ms cadence, 10 s timeout).

A header-line indicator on the `*Agent Harbor*` buffer shows daemon state: `AH ● connected`, `AH ◐ starting`, `AH ✗ disconnected`. Clicking the indicator opens the `*Agent Harbor Logs*` output buffer.

## Task-to-Workspace Coupling

### The Emacs advantage [status:proposed]

Emacs already has a mature model for opening non-local files: TRAMP and generic
file-name handlers. A filename such as `/ssh:user@host:/path/to/file` is edited
with normal Emacs commands, and the handler intercepts file reads, writes,
directory listings, attributes, rename/copy/delete, and process operations.
Agent Harbor should use the same pattern instead of an OS mount/device-map
retarget.

When the M36 decision record says Model B, it is using historical milestone
terminology for live in-window retarget, not the BranchFS file-name handler
below. macOS does not support Model B because it has no per-process FS-view
primitive for an arbitrary user-launched editor. See the
[M36 decision record](../../milestones/Editor-Support/Editor-Support.milestones.org), the Linux characterization
report [Retarget-Behavior-Linux](../AgentHarborFS/Retarget-Behavior-Linux.md), and
the Windows characterization report
[Retarget-Behavior-Windows](../AgentHarborFS/Retarget-Behavior-Windows.md). The sandboxed-Emacs power-user mode is therefore Linux/Windows-only. It is distinct from the BranchFS handler path.

The package therefore supports two branch locations:

- **Real branch path**: when the daemon reports a mounted branch path, re-rooting
  a frame updates `default-directory`, refreshes `project.el`, reloads buffers
  under the old branch path, and refreshes Magit/vc.
- **BranchFS virtual filename**: when the branch is remote, lazily imported, or
  intentionally virtual, buffers use names like
  `agent-harbor://branch/<bid>/<path>` or a TRAMP-style
  `/agent-harbor:<bid>:/<path>`. The file-name handler talks to the daemon and is
  read/write for mutable branch heads.

The old sandboxed-Emacs retarget path is no longer a product mode. Existing
degraded tests and code may remain until the retirement milestone removes them,
but new work should use BranchFS handlers plus real branch paths.

### What "re-root the frame" means [status:proposed]

When the user focuses a different task in the side window, `agent-harbor-workspace-reroot` runs. The driver is the **change manifest** returned by the daemon (a list of `(:path P :kind K)` plists where `K ∈ (added modified deleted tree-replaced)`); `file-notify`-derived events are _not_ the only signal, because BranchFS provider events and AgentHarborFS branch updates can originate outside this Emacs process.

1. **Capture state of the outgoing branch** — collect the set of file-visiting buffers whose `buffer-file-name` is under the outgoing branch's path. Group them by _clean_ (no unsaved changes), _modified_, and _transient_ (Dired, Magit, compilation, etc.).
2. **Handle modified buffers** — based on `agent-harbor-on-switch-modified` (default: `prompt`; alternatives `stash`, `keep`, `kill`):
   - `prompt`: open a one-window dialog listing modified buffers with per-buffer choices (save / keep open across switch / discard). The user can `Cancel` to abort the switch.
   - `stash`: save modified buffer contents to a per-task scratch location (`~/.cache/agent-harbor/emacs-stash/<task-id>/`) and revert. Restored on next focus.
   - `keep`: leave them open; the user may end up with buffers from two branches active simultaneously (rare but valid).
   - `kill`: silently revert (after saving). Aggressive; not the default.
3. **Ask the daemon for the change manifest** with `POST /api/v1/sessions/<new-task>/sandbox-diff?from=<old>&to=<new>` when both branch ids are known.
4. **Compute the target branch root** from the daemon's task record. Prefer the real mount path (e.g. `/mnt/agentharborfs/branches/<branch-id>/`) when available; otherwise use the BranchFS virtual root `agent-harbor://branch/<branch-id>/`.
5. **Re-root the frame's project** — set `default-directory` of the frame's selected window to the real path or virtual root; clear `project-current`'s cache via `(project-forget-projects-under old-root)` where possible; add the new root with `(project-remember-project)` when `project.el` accepts it.
6. **Drive buffer refresh off the manifest.** For each `(:path P :kind K)`:
   - `K = modified`: if a file-visiting buffer exists at `<old>/P`, find its `<new>/P` counterpart; if it exists and the buffer is clean, call `(revert-buffer-quick)`; otherwise honour the modified-buffer policy from step 2.
   - `K = added`: nothing to revert; refresh the Dired buffer for the parent dir if visible via `(dired-revert)`.
   - `K = deleted`: kill the buffer (or, with `agent-harbor-keep-orphan-buffers t`, mark it with a buffer-local `agent-harbor-orphan` flag and a header-line warning); refresh the Dired buffer for the parent dir.
   - `K = tree-replaced`: treat as `modified` for every visited buffer under the subtree, plus a Dired refresh at the subtree root.
7. **Cycle file-notify watches**: `(file-notify-rm-watch desc)` on every watch registered under the old branch path, then re-add as needed. Disables `global-auto-revert-mode`'s polling during the cycle to avoid spurious revert prompts.
8. **Refresh Magit / vc / Dired**: when Magit is loaded, `(magit-refresh-all)`; for each non-Magit buffer in the affected set, `(vc-refresh-state)`; for vc-dir buffers, `(vc-dir-refresh)`.
9. **Refresh transient buffers (`compilation-mode`, `grep-mode`, `xref-buffer-mode`)** — kill them with a notification, since their contents reference outgoing-branch paths and cannot be naively remapped.
10. **Restart LSP**: if `eglot` is active in a refreshed buffer, `(eglot-shutdown)` + `(eglot)` re-attach. If `lsp-mode` is active, `(lsp-restart-workspace)`. Both packages support `workspace/didChangeWatchedFiles` notifications; for completeness the extension synthesizes those from the manifest so partially-LSP-aware buffers still get accurate updates without a full restart.
11. **Fire the hook** — `agent-harbor-after-reroot-hook` is run with `(new-task-id manifest)`, for users to plug in their own refresh logic.

### What is _not_ attempted [status:proposed]

- Re-rooting _all frames_ of the running Emacs instance. The package re-roots the _frame_ the user invokes the switch from. Multiple frames at different tasks are supported (and recommended for users who juggle ≥3 tasks).
- Magically migrating running shell/term/eshell processes across branches. Active shell buffers are _not_ reverted — their CWD remains where the user left it. The user can manually `cd` or open a new shell with `C-c h s` (binding for `agent-harbor-open-agent-shell`, which opens a shell rooted at the focused task's branch).
- Bypassing AgentHarborFS's design: like the VS Code spec, this spec does _not_ attempt live in-process remapping of a fixed path. Each branch lives at its own filesystem path or BranchFS URI; the frame just changes which root it cares about.

### BranchFS file-name handler [status:proposed]

`agent-harbor-branchfs.el` registers an Emacs file-name handler for
`agent-harbor://...` names and, optionally, a TRAMP-style method. It implements
the file operations normal editing needs:

- `insert-file-contents`, `write-region`, `file-attributes`, `file-exists-p`,
  `directory-files`, `file-name-completion`, `make-directory`, `delete-file`,
  `delete-directory`, `rename-file`, `copy-file`, and `set-file-modes` where
  the daemon can support them.
- `file-notify-add-watch` backed by daemon branch-update events when available.
- `process-file` / `start-file-process` only when the branch can be mapped to a
  real local path or a future daemon execution endpoint. Until then, shells,
  Magit, Eglot, compilation, and debuggers should prefer real branch paths.

Mutations call the BranchFS REST write endpoints with expected-head metadata.
Stale writes raise `file-error` with conflict details instead of overwriting the
agent's latest branch head. Immutable snapshot/base names and read-only share
tokens throw a permission error from every mutating operation.

### Cross-task file open [status:proposed]

When the user clicks a card from a task that is _not_ the current frame's focus:

- Default behaviour (`agent-harbor-cross-task-files: 'preview`): open the file in a _read-only_ buffer. For local branch paths this can be a normal `find-file-read-only` buffer; for snapshots, remote branches, or Emacs instances that are not rooted in the branch, it uses an immutable BranchFS virtual filename backed by daemon reads. The buffer has a header-line warning _"Read-only preview from task <id>. M-x agent-harbor-switch-to-task to focus."_
- With `agent-harbor-cross-task-files: 'switch`: re-root the frame to the foreign task and then open the file normally. If the branch is virtual, normal editing is backed by the BranchFS file-name handler.
- With `agent-harbor-cross-task-files: 'new-frame`: open a new Emacs frame, re-root it to the foreign task, and open the file there.

## Magit / vc Integration [status:proposed]

The package does _not_ fight Magit. Two complementary integrations:

1. **Magit "agent edits" section**. When the focused task's branch differs from the underlying Git tree (the agent has uncommitted AgentHarborFS changes), `agent-harbor-scm.el` contributes a custom Magit section named _Agent Harbor_ under the Magit status buffer, listing per-file changes the agent has made _on this task's branch_ but not yet committed to Git. Selecting an entry opens an Ediff against the task's base. This is analogous to the VS Code spec's custom Source Control provider but expressed in Magit’s idioms.
2. **Commit / checkpoint affordances**. From the _Agent Harbor_ section, `c` opens a commit message buffer (Magit-style) that, on `C-c C-c`, calls `POST /api/v1/sessions/<id>/checkpoint` with the message. This checkpoints the agent's working state without forcing a git-commit.

When Magit is not installed (vanilla `vc-mode` only), the package falls back to a simpler `*Agent Harbor: Changes*` buffer with a less-featured list.

## URI Handling [status:proposed]

The package registers an `ah://` org-link handler:

```elisp
(with-eval-after-load 'ol
  (org-link-set-parameters
   "ah"
   :follow #'agent-harbor-uri-follow
   :export #'agent-harbor-uri-export))
```

Clicking `[[agent-harbor:task/<id>]]` in any Org buffer focuses the corresponding task in the current frame's side window. `emacsclient` handler registration (`agent-harbor://...` from the OS) is documented in [Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md) and routes through `emacsclient -e "(agent-harbor-uri-open \"...\")"`.

The handler also accepts `agent-harbor://fs/branch/<bid>` and `agent-harbor://fs/snapshot/<sid>` URLs, which may carry `?host=` and `?token=` query parameters for cross-machine imports per [Cross-Machine Branch Sharing](../AgentHarborFS/Cross-Machine-Branch-Sharing.md). For these, `agent-harbor-uri-open` asks the daemon to ensure the identifier is reachable (lazy-fetching blobs as needed). If the daemon returns a local mount, Emacs `find-file`s the resulting path; otherwise branch URLs open through the BranchFS file-name handler and snapshot URLs open through an immutable handler path. Imports take a deferred form: the URI handler returns immediately and the side-window timeline surfaces a _"Fetching branch …"_ notification that resolves to a _"Branch ready: open"_ link when the manifest plus the prefetch warm-up set is materialized.

## Configuration

Customizable via `M-x customize-group RET agent-harbor RET`:

| Variable                             | Default        | Description                                                                                                                                                                                                                                                                  |
| ------------------------------------ | -------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-harbor-daemon-url`            | `nil` (auto)   | Override auto-discovered daemon URL.                                                                                                                                                                                                                                         |
| `agent-harbor-auto-start-daemon`     | `t`            | Launch `ah webui --background` if not running.                                                                                                                                                                                                                               |
| `agent-harbor-sidebar-width`         | `0.30`         | Fraction of frame width.                                                                                                                                                                                                                                                     |
| `agent-harbor-sidebar-side`          | `'right`       | `'right` or `'left`.                                                                                                                                                                                                                                                         |
| `agent-harbor-on-switch-modified`    | `'prompt`      | `prompt` \| `stash` \| `keep` \| `kill`.                                                                                                                                                                                                                                     |
| `agent-harbor-keep-orphan-buffers`   | `nil`          | Keep buffers whose path doesn't exist on the new branch.                                                                                                                                                                                                                     |
| `agent-harbor-cross-task-files`      | `'preview`     | `preview` \| `switch` \| `new-frame`.                                                                                                                                                                                                                                        |
| `agent-harbor-activity-card-density` | `'comfortable` | `compact` \| `comfortable`.                                                                                                                                                                                                                                                  |
| `agent-harbor-auto-follow`           | `t`            | Whether new cards scroll the timeline by default.                                                                                                                                                                                                                            |
| `agent-harbor-new-instance-target`   | `'auto`        | `auto` \| `frame` \| `mux-pane` \| `mux-tab` \| `mux-window` \| `terminal-window`. Controls where _Open in new instance_ spawns the new Emacs. `auto` picks the best fit for the current host (GUI → frame; terminal-in-mux → `mux-tab`; bare terminal → `terminal-window`). |
| `agent-harbor-voice-mode`            | `'disabled`    | `disabled` \| `click-to-talk` \| `hold-to-talk` \| `always-on`.                                                                                                                                                                                                              |
| `agent-harbor-voice-record-program`  | `"sox"`        | External recorder used by voice-input.                                                                                                                                                                                                                                       |
| `agent-harbor-notifications`         | `'modeline`    | `silent` \| `modeline` \| `notify` (uses `notify.el`).                                                                                                                                                                                                                       |

## Keybindings (default prefix `C-c h`)

Suggested defaults; everything is rebindable. Doom/Spacemacs users will likely re-prefix.

| Binding   | Command                             | Description                                                                                      |
| --------- | ----------------------------------- | ------------------------------------------------------------------------------------------------ |
| `C-c h o` | `agent-harbor`                      | Open / focus the side window.                                                                    |
| `C-c h n` | `agent-harbor-new-task`             | Open the task-entry buffer.                                                                      |
| `C-c h t` | `agent-harbor-switch-task`          | `completing-read` of active tasks.                                                               |
| `C-c h r` | `agent-harbor-reply`                | Move point to the reply input.                                                                   |
| `C-c h s` | `agent-harbor-open-agent-shell`     | Shell rooted at focused task's branch.                                                           |
| `C-c h O` | `agent-harbor-open-in-new-instance` | Open the focused (or `completing-read`-picked) task in a new frame / mux pane / terminal window. |
| `C-c h w` | `agent-harbor-open-in-webui`        | Browse focused task in the WebUI.                                                                |
| `C-c h d` | `agent-harbor-daemon-status`        | Show daemon diagnostics.                                                                         |

Inside `agent-harbor-mode` (the side window), no `C-c h` prefix is required — `n`, `p`, `RET`, `TAB`, `f`, `/`, `g r`, etc. apply directly, in line with `magit-section-mode` conventions.

## Performance and Reliability

- **Cold start**: under 200 ms from `(agent-harbor)` invocation to first paint of the side window, on a warm Emacs. SSE connection establishment counted separately. [status:proposed]
- **Idle CPU**: SSE filter parses lines incrementally; idle CPU should be indistinguishable from a quiet Emacs. [status:proposed]
- **Stress test**: 50 active tasks × 100 events per second sustained for 5 minutes without UI lag (timeline rendering uses overlay batching and `redisplay-skip-fontification-on-input` while typing). [status:proposed]

## Compatibility

- **Emacs**: 29+ (uses `pixel-scroll-precision-mode`, modern `treesit`-friendly faces, native `JSON` parsing). Builds on Emacs 28 are tested but not supported. [status:proposed]
- **Doom / Spacemacs**: tested layers. The package provides a Doom module `agent-harbor` and a Spacemacs layer `agent-harbor`. [status:proposed]
- **OS**: macOS 13+, Linux. Windows is best-effort (depends on AgentHarborFS Windows mount; tested under MSYS / Git Bash). [status:proposed]
- **External dependencies**: `plz.el` (REST), `magit-section` (UI; _not_ the full `magit` — though `magit` is recommended). `curl` on `PATH` for SSE.

## Testing Strategy

Three layers, mapping onto the structure documented in the [Editor Support testing architecture](Editor-Support.md#testing-architecture):

### Layer 1 — Headless ViewModel tests (TypeScript, Vitest) [status:proposed]

The shared `webui/shared/viewmodel/` package plus the Emacs-specific `ide-plugins/emacs/viewmodel-src/` package are unit-tested in Vitest without any Emacs host. The Emacs-specific ViewModels capture decision trees that have an Emacs-flavoured shape but no Emacs-only runtime dependency:

- `SwitchModifiedBuffersVM` — the prompt / stash / keep / kill decision for buffers that are dirty when the user switches tasks.
- `RerootSequenceVM` — consumes the change manifest, produces an ordered list of `(buffer, action)` pairs the Elisp dispatcher executes.
- `FaceMappingVM` — maps the activity-card semantic types to Emacs face names, parameterized by the user's theme.
- `MultiplexerTargetVM` — given `(host-is-gui, has-mux, mux-kind)` chooses between `frame` / `mux-pane` / `mux-tab` / `mux-window` / `terminal-window`.

Same coverage target as the VS Code spec (≥ 90 %). Authored in TypeScript; generated `cl-defstruct` schemas and a JSON-RPC sidecar make the ViewModels callable from Elisp at runtime, but the **tests themselves never load Emacs** — they run in plain Node under Vitest.

### Layer 2 — Scenario-driven end-to-end tests with `tui-testing` [status:proposed]

The MVP test framework for layer 2 is the in-repo **[`tui-testing`](../../crates/tui-testing/)** crate spawning `emacs -nw` (or `emacsclient -t` against a test-daemon) in a controlled PTY, driven by **scenario YAML files** loaded into the [`LlmMockServer`](../../crates/llm-api-proxy/) — mirroring the project's [Unified E2E pattern](../../tests/unified-e2e/Unified-E2E-Test-Design.md). The harness starts a real `ah webui` daemon plus a real `LlmMockServer` plus optional fleet executors, posts one kick-off prompt, and then **only drives the editor and asserts on the rendered surface**. All agent activity the editor consumes is produced by real production code reacting to the scripted LLM responses.

#### Shared infrastructure with the Vim extension

The agent-harbor sidebar renders to a monospaced terminal grid; **the visible content is identical to what the Vim extension renders in its side panel** (status glyphs, task rows, magit-section-style folds, activity-card layout, reply overlay — all the same characters in the same grid positions, modulo per-host theme color). Page objects that parse the grid into structured assertions are therefore shared between the two editors in **`tests/ide-e2e/harness/`**:

```
tests/ide-e2e/harness/
├── Cargo.toml
├── src/
│   ├── harness/
│   │   ├── mod.rs
│   │   ├── scenario_harness.rs   # ScenarioHarness — wraps daemon + LlmMockServer + executors
│   │   ├── daemon.rs              # ah webui subprocess management
│   │   ├── llm_mock.rs            # LlmMockServer subprocess management
│   │   └── workspace.rs           # Seeded workspaces, fixtures, change-manifest harnesses
│   ├── host/
│   │   ├── mod.rs
│   │   └── editor_host.rs         # EditorHost trait — implemented per editor
│   └── page_objects/
│       ├── mod.rs
│       ├── side_panel.rs          # SidePanel — the *Agent Harbor* buffer / panel
│       ├── header_row.rs          # HeaderRow — daemon status indicator
│       ├── accordion.rs           # ActiveTasksSection — fold + task rows
│       ├── focused_task.rs        # FocusedTaskHeader — title, agent count, stream picker
│       ├── timeline.rs            # ActivityTimeline — card list, expand/collapse, search
│       ├── activity_card.rs       # ActivityCard, CardKind enum
│       ├── task_entry.rs          # TaskEntryView — fields, agents, prompt
│       ├── reply_overlay.rs       # ReplyOverlay
│       └── notifications.rs       # Notification indicators and channel-routing badge
└── tests/                          # No tests here — consumed by per-editor crates
```

The `EditorHost` trait abstracts the editor-control-plane differences:

```rust
pub trait EditorHost {
    /// Send keystrokes to the editor (PTY input).
    async fn keys(&mut self, keys: &str) -> Result<()>;

    /// Execute a high-level user-visible command — M-x foo RET in Emacs, :Foo<CR> in Neovim.
    async fn execute(&mut self, command: &str) -> Result<()>;

    /// Evaluate an in-editor expression and return the result. Emacs uses emacsclient -e (Elisp);
    /// Neovim uses --remote-expr / nvim_eval (Lua/Vimscript). Returns serde_json::Value.
    async fn eval<T: DeserializeOwned>(&mut self, expr: &str) -> Result<T>;

    /// Read the current vt100-parsed screen.
    fn screen(&self) -> &Screen;

    /// Read the normalized screen (timestamps / cursor positions stripped) for snapshots.
    fn normalized_screen(&self) -> String;
}
```

The shared page objects take `&mut dyn EditorHost` and parse `screen()` for visible structure / use `eval()` for in-editor structural state. Per-editor crates implement only the adapter — no page-object code duplicated.

#### Per-editor crate

```
tests/ide-e2e/emacs/
├── Cargo.toml                       # depends on the tests/ide-e2e/harness crate
├── src/
│   └── emacs_host.rs                # EmacsHost — implements EditorHost via tui-testing PTY +
│                                    # an emacsclient socket to the test instance
├── tests/
│   ├── smoke.rs                     # Loads the package, header row renders, daemon detected
│   ├── scenario_single_task.rs      # scenarios/single-task-impl-then-review.yaml
│   ├── scenario_feedback_immediate.rs  # scenarios/feedback-request-immediate-response.yaml
│   ├── scenario_feedback_delayed.rs    # scenarios/feedback-request-delayed-response.yaml
│   ├── scenario_presence_change.rs     # scenarios/presence-change-mid-task.yaml
│   ├── scenario_two_milestone_fleet.rs # scenarios/two-milestone-with-fleet.yaml
│   ├── scenario_branch_switch.rs       # scenarios/branch-switch-with-change-manifest.yaml
│   ├── scenario_cross_task_preview.rs  # scenarios/cross-task-preview.yaml
│   ├── scenario_remote_import.rs       # scenarios/remote-branch-import.yaml
│   └── magit_integration.rs            # No scenario — pure plugin-integration test
└── fixtures/
    └── init/                            # init.el variants: vanilla, +magit, doom-like, spacemacs-like
```

Each scenario test is small because the harness does the heavy lifting:

```rust
#[scenario_test("scenarios/feedback-request-immediate-response.yaml")]
async fn emacs_renders_feedback_request_and_user_response(
    harness: ScenarioHarness,
) -> Result<()> {
    let mut emacs = EmacsHost::spawn(&harness, "fixtures/init/vanilla.el").await?;

    emacs.execute("agent-harbor").await?;
    let sidebar = SidePanel::parse(&mut emacs).await?;
    sidebar.accordion.wait_for_task_count(&mut emacs, 1, Duration::from_secs(5)).await?;

    // The scenario drives the supervisor to issue a feedback request a few cards in
    let timeline = SidePanel::parse(&mut emacs).await?.timeline;
    let card = timeline.wait_for_card(
        &mut emacs,
        |c| matches!(c.kind, CardKind::FeedbackRequest),
        Duration::from_secs(10),
    ).await?;
    assert!(card.summary.contains("Approve"));

    // Respond inline
    let reply = SidePanel::parse(&mut emacs).await?.reply
        .expect("reply overlay visible while feedback is pending");
    reply.type_text(&mut emacs, "yes, ship it").await?;
    reply.submit(&mut emacs).await?;

    // The scenario expects the supervisor to incorporate the response and advance
    timeline.wait_for_card(
        &mut emacs,
        |c| matches!(c.kind, CardKind::Completed),
        Duration::from_secs(10),
    ).await?;

    // Visual regression
    insta::assert_snapshot!(emacs.normalized_screen());

    Ok(())
}
```

Parsing strategy:

1. **In-Emacs introspection where possible.** The package exposes a test-mode helper `(agent-harbor-test-side-panel-state)` returning an alist of buffer regions with their text-properties. `EmacsHost::eval` calls it via `emacsclient -e`, the page object deserializes the result. Far more reliable than parsing the raw screen.
2. **vt100 screen for rendering** assertions that must reflect what the user actually sees: line truncation, fontification correctness, header-line text. These use `insta` snapshot golden files with a screen-normalization pass.

The hybrid is essential — pure screen-scraping is fragile under magit-section's text-property-heavy rendering; pure introspection misses visual regressions.

#### Scenario authoring

Scenarios live in `tests/ide-e2e/scenarios/` (cross-language, shared with Vim and VS Code) and follow the [Scenario Format](../Scenario-Format.md) with the role-tag extension. A scenario for editor tests typically defines:

- The seeded workspace (specs, memory files, milestone files).
- The fleet executor topology (often empty — most editor tests don't need fleet).
- The role-tagged LLM-response timeline (Manager → Implementer → Coordinator → Reviewer → Supervisor, mirroring the [Unified E2E pattern](../../tests/unified-e2e/Unified-E2E-Test-Design.md)).
- Test-orchestrator hooks: when to expect a feedback request, when the user's presence changes, etc.

The same YAML files drive the Vim and VS Code test suites, so adding a scenario benefits all three.

#### CI integration

- `just ide-test-emacs-smoke` runs `tests/smoke.rs` plus the first scenario on every PR. Target wall-clock under 60 s.
- `just ide-test-emacs-ui` runs the full scenario suite on every PR. Target wall-clock under 6 min.
- Tested against Emacs 29 and 30 (both pinned via `nix`); 29 is the minimum, 30 is the rolling stable.
- Doom and Spacemacs integration is verified by alternate init files in `fixtures/init/`; the same page objects work because the side-window structure is identical.

### Layer 3 — End-to-end against the real daemon [status:proposed]

Same Layer-2 page objects, replacing the mock daemon fixture with a real `ah webui --background`. Runs nightly. Verifies the wire-protocol contract.

### Manual scenarios

A short `test/manual-checklist.org` covers items the automated suites cannot — voice-input quality, theme parity in light/dark schemes on different color themes, behaviour under `EXWM` or `pgtk`-vs-Xorg Emacs builds. Run pre-release; the checklist is the gate, not green CI alone.

## Packaging and Distribution

The package is published to **`agent-harbor/agent-harbor.el`**, a generated
mirror of `ide-plugins/emacs/` in this monorepo. A MELPA recipe's `:files`
glob can reach into a subdirectory, and ours did, but `package-build` clones
the whole repository on every build and MELPA's contributing guide asks for a
dedicated repository in this situation — as does every `straight.el` or
`package-vc` user, who would otherwise clone hundreds of megabytes to install
a few tens of kilobytes of Elisp. So the mirror is the delivery artifact and
the monorepo stays the single source of truth. See [`ide-plugins/mirrors/README.md`](../../ide-plugins/mirrors/README.md)
for the mechanism and `scripts/ide-publish-editor-mirrors.cjs` for the
publisher.

- **Mirror**: published and tagged on every `v*` release tag; `straight.el`,
  `package-vc-install` and Doom's `package!` install from it today.
  [status:implemented]
- **MELPA**: the recipe to submit lives at `packaging/melpa/agent-harbor` and
  now points at the mirror rather than at `ide-plugins/emacs/*.el` in the
  monorepo. Adding a package to MELPA is a one-time pull request against
  `melpa/melpa` and cannot be automated; once merged, MELPA
  builds from the mirror's default branch and MELPA Stable from its version
  tags, which the release workflow pushes, so nothing is needed per release.
  [status:proposed]
- **MELPA conventions**: the header and footer rules MELPA enforces — the
  `;;; <file> --- <summary>` first line, `lexical-binding`, Commentary and
  Code sections, `provide`, the `ends here` footer, and `Version:`,
  `Package-Requires:`, `URL:`, `Keywords:` on the main file — are checked over
  the whole tree by the publisher, so a new file cannot reach a MELPA build
  without them. [status:implemented]
- **Nix**: `nix build .#agent-harbor-emacs` builds the package with
  `emacsPackages.trivialBuild` from the same fileset the publisher copies, for
  `programs.emacs.extraPackages` in a home-manager configuration.
  [status:implemented]
- **Bundled with `ah`**: `ah editor install emacs` drops a recipe into the
  user's MELPA pinned set (or installs from source if the user is not on
  `package.el` / `straight.el`). Mirrors the `ah editor install vscode`
  workflow. [status:proposed]
- **Doom**: a published module under `:tools agent-harbor`. The module source
  ships in the mirror at `doom/modules/tools/agent-harbor/`.
  [status:proposed]

### Version coupling

The package and `ah` are published from one tag and carry the same version,
but a user installs them separately — package from MELPA or `straight.el`,
`ah` through Homebrew, a tarball or Nix — so they drift. The failure drift
produces is silent: `/`, `~` and `@` completion in a task prompt returns
nothing because `ah autocomplete --json` is missing or too old.

- `agent-harbor-version` — the published version, or `0.0.0-dev` in a monorepo
  checkout, kept in step with the `Version:` header `package.el` reads. A
  dev-channel publish uses a `snapshot` suffix rather than `-dev`, because
  `version-to-list` rejects an unknown suffix and `package.el` calls it on
  that header. [status:implemented]
- `agent-harbor-ah-minimum-version` — the oldest `ah` release providing every
  CLI surface the package calls. Maintained by hand, with the reason recorded
  beside it. [status:implemented]
- `M-x agent-harbor-doctor` reports the Emacs version against the floor, the
  package version, whether `ah` is present and new enough, whether
  `ah autocomplete` exists, and the daemon state. The Emacs counterpart of
  `:checkhealth agent-harbor`. [status:implemented]
- The publisher refuses to publish a version below the declared floor, a
  combination no `ah` release can satisfy. [status:implemented]

## Milestones (initial)

| #   | Milestone                                                  | Notes                                                                |
| --- | ---------------------------------------------------------- | -------------------------------------------------------------------- |
| 1   | REST + SSE clients + daemon discovery (no UI).             | Verifies the wire protocol end-to-end.                               |
| 2   | Side-window scaffold + Active Tasks accordion (read-only). | Standalone deliverable.                                              |
| 3   | Activity timeline rendering.                               | Pure read path; mirrors the WebUI's card vocabulary.                 |
| 4   | Task-entry buffer.                                         | First write-path interaction.                                        |
| 5   | Reply input + voice.                                       | Voice optional.                                                      |
| 6   | Workspace re-rooting (frame focus + buffer refresh).       | Most subtle deliverable; needs the dialog flow for modified buffers. |
| 7   | Magit / vc integration.                                    | Custom Magit section.                                                |
| 8   | URI handler + Org-link integration.                        | Round-tripped with the OS-level `ah://` handler.                     |
| 9   | MELPA submission.                                          | Mirror and recipe landed; the `melpa/melpa` pull request is manual.  |

## Risks

| Risk                                                                                    | Likelihood | Impact | Mitigation                                                                         |
| --------------------------------------------------------------------------------------- | ---------- | ------ | ---------------------------------------------------------------------------------- |
| SSE via `curl` subprocess is fragile across platforms.                                  | Medium     | Medium | Fall back to long-polling against the daemon as a configurable transport.          |
| `magit-section` API changes between Magit releases.                                     | Low        | Medium | Pin a minimum Magit version; integration test against the two most recent stables. |
| Re-rooting trashes a buffer with unsaved changes the user actually wanted to keep.      | Medium     | High   | Default to `'prompt`; never silently kill modified buffers.                        |
| Doom Emacs's lazy-loading interacts badly with `add-hook` calls in `agent-harbor-mode`. | Medium     | Low    | Provide a Doom module that explicitly autoloads the right entry points.            |
| Voice recorder binary differs per OS / distro.                                          | High       | Low    | Make the recorder configurable; ship sensible defaults; document.                  |

## Open Questions

1. [status:open] Should the package depend on `magit-section` directly (clean for Magit users) or vendor a stripped copy (avoids the dependency)? Leaning depend.
2. [status:open] Should the side window be sticky across frame changes (persists when the user switches frames) or per-frame? Per-frame matches Emacs idioms; sticky matches the WebUI's mental model.
3. [status:open] How aggressively should the package refresh buffers on switch — at the granularity of "any buffer rooted under the old branch" or only "buffers the user actually visits in the side-window timeline"? The first is more correct; the second is faster on large workspaces.
4. [status:resolved] Voice input via the daemon: does the daemon expose a streaming transcription HTTP/WS endpoint, or only file-upload-based? If the latter, we accumulate audio chunks until `silence > threshold`, then upload. Answer (approved 2026-11-21 by Zahary Karadjov): The daemon exposes both: `POST /api/v1/voice/transcriptions` for a finished recording, and the always-on stream (`POST /api/v1/voice/always-on`, chunks) for streaming ([REST-Service/API.md](../REST-Service/API.md) § Voice Input, TTS, and Calls). The read-back needs only the finished transcript.
5. [status:open] EXWM users (Emacs as a window manager) may want the side window to behave specially — e.g. host the WebUI in an X11 frame. Out of scope for MVP; raise as a feature request if asked.
