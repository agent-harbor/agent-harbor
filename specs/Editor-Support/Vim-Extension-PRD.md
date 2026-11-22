---
title: Vim / Neovim Extension — Product Requirements and UI Specification
status: proposed
last_updated: 2026-05-18
---

# Vim / Neovim Extension PRD

## Summary

A plugin (`agent-harbor.nvim`, with a `vim/` compatibility shim) that surfaces Agent Harbor's task management and live agent-activity views inside (Neo)Vim, in a side panel that mirrors the feature set of the [VS Code extension](VS-Code-Extension-PRD.md) and the [Emacs extension](Emacs-Extension-PRD.md). Selecting an active task in the panel re-roots the current tab/window (`:cd`, file explorer, `:Gstatus`, terminals, search) onto that task's AgentHarborFS branch when a real branch path exists, or focuses daemon-backed BranchFS buffers when the branch is remote or intentionally virtual.

Neovim is the primary target — the implementation language is Lua, the UI uses floating windows and extmarks, and async I/O uses Neovim's native `vim.loop` (libuv) and `vim.system`. Vim 9 is supported best-effort with a smaller feature set; details in [Vim 9 Compatibility](#vim-9-compatibility).

## Goals

- A (Neo)Vim user can run, monitor, and steer Agent Harbor tasks without leaving the editor. [status:proposed]
- The activity-timeline rendering matches the WebUI's vocabulary — same card types, statuses, color semantics — translated to Neovim's highlight groups. [status:proposed]
- Switching the focused task transparently re-roots the (Neo)Vim instance to the task's AgentHarborFS branch: `:cd`, all loaded buffers, `:Gstatus` / `:Gitsigns` refresh, `:Telescope` / `fzf-lua` search scopes update. [status:proposed]
- Works against a locally running `ah webui` daemon on macOS, Linux, and Windows. [status:proposed]
- Plays nice with the major plugin managers (`lazy.nvim`, `packer.nvim`, `vim-plug`); no hard dependency on any of them. [status:proposed]

## Non-Goals

- Reimplementing Fugitive / Gitsigns / Neogit for AgentHarborFS — the plugin integrates with whichever of those the user has installed. [status:proposed]
- A non-modal UI. The side panel respects Neovim's modal model: it has a normal mode, an insert mode for the reply input, etc. [status:proposed]
- Authenticating to remote Agent Harbor clusters in the MVP. [status:proposed]
- Full feature parity with Neovim under Vim 9. The Vim 9 build covers the read path (timeline display, task selection, file reveal) and omits the write path features (reply input, voice, task entry) that depend on Neovim-only primitives. The one write-path exception is the "External-Editor Task Prompt Mode" below, which needs only `system()` and `json_decode()`. [status:proposed]

## Related Documents

- [Editor Support Overview](Editor-Support.md) — shared feature set across editor families.
- [VS Code Extension PRD](VS-Code-Extension-PRD.md) — sibling spec; this PRD references it for rationale rather than restating.
- [Emacs Extension PRD](Emacs-Extension-PRD.md) — sibling spec; the workspace-coupling story here closely follows the Emacs spec's, with Neovim's primitives.
- [WebUI PRD](../WebUI-PRD.md) and [Agent Activity TUI PRD](../Agent-Activity-TUI-PRD.md) — the surface mirrored.
- [AgentHarborFS Branch-Directory Architecture](../AgentHarborFS/Branch-Directory-Architecture.md).
- [REST API](../REST-Service/API.md).
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md).
- [Agent Harbor GUI](../Agent-Harbor-GUI.md) — daemon discovery convention.

## Audience

Same as the VS Code PRD, with the additional assumption that the user is comfortable with Neovim's modal model and Lua plugin ecosystem.

## Key Use Cases

1. `:AgentHarbor` (or `<leader>ah`) opens the side panel in the current tab page. [status:proposed]
2. `:AgentHarborNew` (or `<leader>an`) opens the task-entry floating window. [status:proposed]
3. Selecting a task in the panel re-roots the (Neo)Vim instance to the task's AgentHarborFS branch: `:cd` updates, every loaded buffer whose path is under the outgoing branch is reloaded (or stashed, per config) against the new branch, `git`-aware plugins refresh. [status:proposed]
4. Replying to an agent question opens an `inputbox`-style floating prompt; for multi-line replies, a dedicated split. [status:proposed]
5. `:AgentHarborGoto <task-id>` jumps to a specific task, opening it in the current tab page or a new tab according to config. [status:proposed]

## UI Layout

The side panel is a regular Neovim split (default: vertical, right side, 40 columns wide) with a buffer-local filetype `agent-harbor`. Optionally, it can be a floating window pinned to the right edge (config: `panel.style = "floating"` instead of the default `"split"`).

```
┌──────────── (code buffer) ──────────────┬──── [agent-harbor]   right split ─────┐
│ src/lex/tokenizer.rs                    │  ⊕ New Task                  <leader>n │
│                                         │  ────────────────────────────────────  │
│ use std::iter::Peekable;                │  ▾ Active Tasks (12)        [/ filter] │
│                                         │   ● task-A · OIDC … needs input!       │
│                                         │   ● task-B · Parser refactor           │
│                                         │   ● task-C · Bench …                   │
│                                         │   …                                    │
│                                         │  ────────────────────────────────────  │
│                                         │  task-B · Parser refactor              │
│                                         │  3 agents · Stream: implementer ▾      │
│                                         │  ────────────────────────────────────  │
│                                         │  ● thought Reading tokenizer.rs        │
│                                         │  ● read    src/lex/tokenizer.rs        │
│                                         │  ● ran     cargo test -p lex           │
│                                         │  ● edited  src/lex/tokenizer.rs +12-3  │
│                                         │  ● user    Use the simpler peekable…   │
│                                         │  …                                     │
│                                         │  ────────────────────────────────────  │
│                                         │  Reply: <i to insert, <CR> to send>    │
└─────────────────────────────────────────┴────────────────────────────────────────┘
```

### Buffer model [status:proposed]

The panel is a non-modifiable buffer with `buftype=nofile`, `bufhidden=hide`, `swapfile=false`, `filetype=agent-harbor`. Rendering uses:

- `nvim_buf_set_lines` for content.
- `nvim_buf_set_extmark` for inline highlights, foldable sections, icons, and clickable regions.
- `nvim_set_decoration_provider` for dynamic per-line rendering (e.g. card timestamps that update on idle).

Buffer-local keymaps replace the modal model for navigation; `<CR>`, `<Tab>`, `n`/`p`, `j`/`k`, `o`, `g?` are all bound on the panel buffer only.

### Header section [status:proposed]

A two-line region at the top, with extmark-driven virtual text:

- Line 1: `⊕ New Task <leader>an` — clickable region (extmark with `right_gravity = false` and an associated `nvim_buf_get_extmark_by_id`-keyed action). Plain-keyboard equivalent: `gn`.
- Line 2: divider (`────────────`).

### Active Tasks accordion [status:proposed]

A foldable section using Neovim's native folding (manual folds, set by the plugin):

- Top-level fold header: `▾ Active Tasks (N)` / `▸ Active Tasks (N)`. `zo`/`zc`/`za` toggle.
- Each task is a single line, in the order: blocked-on-input first, running, queued, completed.
- Each line is a clickable region; `<CR>` on it focuses the task (re-roots the current tab), `o` opens this task in a _new instance_ per `config.new_instance_target` (default `'auto'`: prefer a fresh tab in the same Neovim if `'tab'`; spawn a new pane/tab/window via the [AH multiplexer adapter](../Terminal-Multiplexers/TUI-Multiplexers-Overview.md) if running under tmux/zellij/wezterm/kitty/iTerm2/screen/Windows-Terminal; spawn a new OS terminal window via the AH terminal-emulator adapter as a last resort), `<C-]>` jumps to its activity card section without re-rooting, `g?` shows a help popover for line-local keys.
- Filter: `/` opens a `vim.ui.input` filter prompt; the panel re-renders with only matching tasks. Cleared with `<Esc>` or empty input.
- Dropdown semantics when collapsed: `<CR>` on the collapsed header opens a `vim.ui.select` listing all tasks — the same dropdown affordance the WebUI uses when the section header is collapsed.
- `C` on a task row (or `:AgentHarborResume [task-id]`, which defaults to the focused task) resumes the task's stopped or interrupted session through `POST /api/v1/sessions/{id}/resume`; a task with no resumable session is refused with a warning and no request. A stopped or interrupted task's status is highlighted `AgentHarborStatusStopped` / `AgentHarborStatusInterrupted`, not the failure group `AgentHarborStatusFailed`, and followed by `(resumable)`. The Vim 9 fallback has the same highlights and `:AgentHarborResume` ([Editor-Support.md](Editor-Support.md), shared feature 3). [status:implemented]

### Focused-task header [status:proposed]

Below the accordion:

- Task title (full, wrapping with extmark virtual text if longer than panel width).
- One line: `N agents · Stream: <session-name>`. `<CR>` on the stream-name region opens a `vim.ui.select` of the task's sessions.
- Action row: `[WebUI]  [Diff Browser]  [Agent Shell]` — clickable regions, also bound to `gw`, `gd`, `gs` respectively.

### Activity timeline [status:proposed]

A series of foldable card sections. Each card is one to N lines:

- Collapsed: `<glyph> <type-label>  <one-line summary>` with extmark icon + color.
- Expanded (`zo` / `<Tab>`): full content of the card (full prompt, full path, full command output capped at `g:agent_harbor_card_max_lines`, default 200).

For `edited` cards: `<CR>` opens an inline diff using `diffthis` against the task's base (a hidden scratch buffer holds the base content fetched from the daemon). For `ran` cards: `<CR>` opens the command output in a horizontal split below.

Navigation keys:

- `j` / `k` — line motion (normal Neovim).
- `]c` / `[c` — next / previous card.
- `]C` / `[C` — next / previous card of the same type.
- `gG` — jump to the latest card.
- `gf` — toggle auto-follow.

### Reply input [status:proposed]

A persistent floating window pinned over the bottom of the panel, two lines tall by default. Press `i` (or `<leader>ar`) to enter insert mode; `<CR>` in normal mode submits, `<Esc>` cancels. For multi-line composition, `<leader>am` opens a dedicated split (a regular modifiable buffer with `filetype=agent-harbor-reply`); `:w` in that buffer submits, `:q!` cancels.

Voice input modes (click-to-talk, hold-to-talk, always-on) are exposed via `:AgentHarborVoice <mode>`; like the Emacs spec, this depends on an external recorder (`sox` / `arecord` / Windows equivalent) plus a daemon transcription endpoint. The transcript returns as a read-back in the reply window, corrections marked, and is sent only on `<CR>` or a spoken OK; the ASR prompt and the anchors come from the visible windows' lines and the cursor ([Voice Read-Back](../Voice-Read-Back.md)). (Approved 2026-11-21 by Zahary Karadjov.) [status:proposed]

## Task Entry Flow [status:proposed]

`:AgentHarborNew` opens a floating window centred in the editor (or a horizontal split at the bottom, depending on `taskEntry.style`). The window contains a `filetype=agent-harbor-task-entry` buffer with a simple field-oriented layout:

```
┌────────────── New Task ──────────────────────────────────────────┐
│  Repository    [ my-org/my-repo                                 ] │
│  Base branch   [ main                                           ] │
│  Agents        [ +1 claude  +1 codex                            ] │
│  Runtime       [ local-agentharborfs                                  ] │
│  Delivery      [ pull-request                                   ] │
│  Open here?    [ ✓ yes ]                                          │
│  ──────────────────────────────────────────────────────────────── │
│  Prompt:                                                          │
│                                                                   │
│  Describe the change…                                             │
│                                                                   │
│  ──────────────────────────────────────────────────────────────── │
│  <C-CR> Start   <C-s> Save draft   <C-q> Cancel                   │
└──────────────────────────────────────────────────────────────────┘
```

- `<Tab>` / `<S-Tab>` move between fields. Fields are implemented as buffer regions with extmark-defined editable ranges; the plugin enforces editability via `TextChangedI` autocmds.
- Agents field accepts `+` / `-` to add/remove instances of a model under cursor.
- The _Repository_ field defaults to the result of `vim.fs.find('.git', { upward = true, path = vim.fn.expand('%:p:h') })` resolved through the daemon's repo lookup.

## External-Editor Task Prompt Mode [status:implemented]

A second, independent entry path: the user runs `ah task create` (or `ah plan`)
in a terminal with no `--prompt`, and `ah` launches `$EDITOR` on a scratch file.
Unlike `:AgentHarborNew` above, Vim here is a _sub-process of `ah`_ and the
prompt is plain text in a file, not a REST payload.

`ftdetect/agent-harbor-task-prompt.vim` maps that file to the
`agent-harbor-task-prompt` filetype, matching the
[Editor scratch-file contract](../CLI/task.md#editor-scratch-file-contract):

```text
<tmp>/agent-harbor/ah-task-prompt-<pid>-<nonce>.ahtask
<tmp>/agent-harbor/ah-plan-prompt-<pid>-<nonce>.ahplan
```

The autocmd patterns pair the basename prefix with the extension
(`ah-task-prompt-*.ahtask`, `ah-plan-prompt-*.ahplan`), so a user's own
`notes.ahtask` is left alone. The patterns contain no `/` and therefore match
the file-name tail, which is deliberate: the temp directory varies per platform,
which is exactly why the contract puts the recognizable part in the basename.

### Completions

The mode offers completion on the same trigger symbols as the TUI dashboard's
prompt textarea — `/` and `~` for filesystem paths, `@` for workspace files —
and it does **not** compute the candidates itself. Both the `omnifunc` and the
auto-trigger shell out to
[`ah autocomplete --json`](../CLI/completion.md#ah-autocomplete), which is the
single authority for both the token rules (where a trigger counts, and what span
a candidate replaces) and the candidate vocabulary.

- `omnifunc` (`<C-x><C-o>`) returns `tokenStart` from `ah` as its `findstart`
  byte column, so the trigger character is part of the replaced span. It returns
  `-3` (cancel, leave the text alone) when no trigger is active or `ah` is
  unreachable.
- Under Neovim the ftplugin also auto-triggers on `TextChangedI`, asynchronously
  via `vim.system` so a repository scan never blocks typing. The request is
  discarded if the cursor moved or insert mode was left while it was in flight,
  and it is skipped entirely while a popup is already open — `complete()`
  narrows the open popup as the user types further. Set
  `vim.g.agent_harbor_task_prompt_autotrigger = false` to require an explicit
  `<C-Space>`.
- Completion items set `equal = 1` so Vim does not re-filter them: `ah` has
  already matched and ranked, and Vim's own prefix filtering would throw away
  every fuzzy hit (`@edi` matches `crates/ah-core/src/editor.rs`).
- `ah` runs with `cwd` set to `AH_PROMPT_WORKSPACE`. The buffer's own directory
  is the temp directory and would resolve `@` against the wrong tree.
- The backtick command palette is deliberately not offered: it is a
  dashboard-only surface.

### Keys

| Key                           | Effect                                                      |
| ----------------------------- | ----------------------------------------------------------- |
| `<C-x><C-o>` / i\_`<C-Space>` | Complete the trigger token at the cursor.                   |
| `<C-s>` (normal)              | Save and hand control back to `ah`.                         |
| `<leader>ak` (normal)         | Empty the buffer, save, and exit — `ah`'s documented abort. |

`commentstring` is `# %s`, matching the hint block `ah` writes and strips.

### Vim 9

Unlike the task-entry float, this mode **is** available under Vim 9: it needs
only `system()` and `json_decode()`. Vim 9 gets the synchronous `omnifunc` path
with no auto-trigger, implemented in `autoload/agent_harbor.vim`.
`ftplugin/agent-harbor-task-prompt.vim` bails out under Neovim so the Lua
ftplugin owns the buffer there.

## Architecture

```
┌────────────────────── Neovim instance ──────────────────────┐
│                                                              │
│  [agent-harbor]   panel buffer                              │
│   ─ extmark-driven UI                                       │
│   ─ subscribes to in-process event broker                   │
│                                                              │
│  Other buffers (code, terminal, gitsigns, telescope, …)     │
│                                                              │
│  ┌── Background workers (Lua + libuv) ───────────────────┐  │
│  │  REST client  (vim.system + curl, or plenary.curl)    │  │
│  │  SSE client   (libuv pipe to curl --no-buffer)        │  │
│  │  Daemon discovery  (PID file read)                    │  │
│  │  Event broker  (dispatches SSE → panel render passes) │  │
│  └────────────────────────────────────────────────────────┘  │
└──────────────────────────────────────────────────────────────┘
                       │
                       ▼ HTTP + SSE on loopback
              ┌────────────────┐
              │  ah webui      │
              │  daemon        │
              └────────────────┘
```

### Module layout [status:proposed]

All paths below are relative to the plugin root at =ide-plugins/vim/= (see [Repository-Layout.md](../Repository-Layout.md)).

```
ide-plugins/vim/
├── lua/agent-harbor/init.lua              ; user-facing setup() entry
├── lua/agent-harbor/config.lua            ; defaults, merge user opts
├── lua/agent-harbor/daemon.lua            ; PID-file discovery, auto-launch
├── lua/agent-harbor/rest.lua              ; REST client (plenary.curl optional)
├── lua/agent-harbor/sse.lua               ; SSE via curl subprocess + uv pipe
├── lua/agent-harbor/events.lua            ; in-process event broker
├── lua/agent-harbor/models.lua            ; task / session / activity types
├── lua/agent-harbor/panel.lua             ; side panel buffer + extmark rendering
├── lua/agent-harbor/timeline.lua          ; activity card rendering
├── lua/agent-harbor/accordion.lua         ; active-tasks fold section
├── lua/agent-harbor/task-entry.lua        ; new-task floating window
├── lua/agent-harbor/task-prompt.lua      ; $EDITOR task/plan prompt completion
├── lua/agent-harbor/reply.lua             ; reply input floating window
├── lua/agent-harbor/workspace.lua         ; re-rooting, buffer refresh
├── lua/agent-harbor/branchfs.lua          ; BranchFS BufRead/BufWrite handlers + explorer
├── lua/agent-harbor/scm.lua               ; gitsigns / fugitive bridge
├── lua/agent-harbor/mux.lua               ; multiplexer dispatch: tmux/zellij/wezterm/kitty/iTerm2/screen/Windows-Terminal
├── lua/agent-harbor/uri.lua               ; ah:// URI handler
├── lua/agent-harbor/voice.lua             ; voice input
├── lua/agent-harbor/highlights.lua        ; default highlight groups
│
├── plugin/agent-harbor.lua                ; commands and default keymaps
├── ftplugin/agent-harbor.lua              ; panel buffer ftplugin
├── ftplugin/agent-harbor-reply.lua        ; reply composition buffer ftplugin
├── ftdetect/agent-harbor-task-prompt.vim ; $EDITOR prompt scratch-file detection
├── ftplugin/agent-harbor-task-prompt.lua ; $EDITOR prompt buffer ftplugin (Neovim)
├── ftplugin/agent-harbor-task-prompt.vim ; $EDITOR prompt buffer ftplugin (Vim 9)
│
├── viewmodel-src/                         ; TypeScript source for Vim-specific ViewModels (Vitest-tested)
├── lua-generated/                         ; Lua tables emitted by ide-plugins/shared/codegen
│
└── autoload/agent_harbor.vim              ; thin Vim 9 shim
```

### REST and SSE [status:proposed]

- **REST**: `vim.system({ 'curl', '...', }, { ... })` for one-shot calls, or `plenary.curl.request` when [`nvim-lua/plenary.nvim`](https://github.com/nvim-lua/plenary.nvim) is installed (autodetected). Both produce equivalent results; `plenary.curl` is preferred for its retry semantics.
- **SSE**: `vim.uv.spawn('curl', { args = { '--no-buffer', '-N', '-H', 'Accept: text/event-stream', url } })` with a libuv stream on stdout. The output is parsed line-by-line in Lua; reconnection logic matches the TypeScript SSE client.

### Daemon discovery [status:proposed]

Same PID-file logic as the VS Code and Emacs specs ([Agent-Harbor-GUI.md §PID File and Port Discovery](../Agent-Harbor-GUI.md#pid-file-and-port-discovery)). Auto-launch via `vim.system({ 'ah', 'webui', '--background' }, { detach = true })` if `auto_start_daemon = true`.

A persistent statusline integration shows daemon health (`AH ●` / `AH ◐` / `AH ✗`); compatible with `lualine.nvim` (provides a component), `mini.statusline`, and the native `statusline`.

## Task-to-Workspace Coupling

### The Neovim advantage [status:proposed]

Vim and Neovim already have a protocol-file precedent through netrw:
`scp://`, `sftp://`, and related URL buffers can be read and written with
ordinary `:edit` / `:write` flows, and netrw provides remote directory browsing.
Agent Harbor should follow that model with `agent-harbor://...` handlers rather
than trying to retarget an OS-level workspace path.

When the M36 decision record says Model B, it is using historical milestone
terminology for live in-window retarget, not the BranchFS protocol buffers
below. macOS does not support Model B because it has no per-process FS-view
primitive for an arbitrary user-launched editor. See the
[M36 decision record](../../milestones/Editor-Support/Editor-Support.milestones.org), the Linux characterization
report [Retarget-Behavior-Linux](../AgentHarborFS/Retarget-Behavior-Linux.md), and
the Windows characterization report
[Retarget-Behavior-Windows](../AgentHarborFS/Retarget-Behavior-Windows.md). The sandboxed-Neovim power-user mode is therefore Linux/Windows-only. It is distinct from the BranchFS handler path.

The plugin supports two branch locations:

- **Real branch path**: when the daemon reports a mounted branch path, switching
  tasks is an editor-level `:tcd` + buffer reload. Terminals, LSP roots, git
  plugins, Telescope/fzf-lua search, and external tools see an ordinary
  filesystem.
- **BranchFS protocol buffers**: when the branch is remote, lazily imported, or
  intentionally virtual, buffers use `agent-harbor://branch/<bid>/<path>` names
  backed by daemon reads and writes. This gives good file editing and directory
  browsing, but it is not a full workspace abstraction like VS Code's.

The old sandboxed-Neovim retarget path is no longer a product mode. Existing
degraded tests and code may remain until the retirement milestone removes them,
but new work should use BranchFS handlers plus real branch paths.

The plugin **does not rely on `:checktime` / `autoread` / `vim.uv.fs_event` to
detect the branch change**. The change manifest and BranchFS provider events are
the canonical refresh signals.

The challenges that remain are editor-side: handling modified buffers gracefully and refreshing the right set of plugin state.

### What "re-root" means [status:proposed]

`require('agent-harbor.workspace').focus(task_id)` runs:

1. **Capture state of the outgoing branch.** Group `:ls!` output into clean / modified / transient buffers under the outgoing branch path.
2. **Handle modified buffers** — based on `config.on_switch_modified` (`'prompt'` default; alternatives `'stash'`, `'keep'`, `'kill'`):
   - `'prompt'`: open a floating window listing modified buffers, with per-buffer choice (save / keep / discard); `q` cancels the switch.
   - `'stash'`: write each modified buffer to `vim.fn.stdpath('cache') .. '/agent-harbor/stash/<task-id>/<basename>'`, then revert. Restored on next focus.
   - `'keep'`: leave them open.
   - `'kill'`: silently `:edit!` each.
3. **Ask the daemon for the change manifest** with `POST /api/v1/sessions/<task-id>/sandbox-diff?from=<old>&to=<new>` when both branch ids are known.
4. **Compute the target branch root** from the daemon's task record. Prefer the real mount path; otherwise use the BranchFS virtual root `agent-harbor://branch/<branch-id>/`.
5. **Update CWD or branch focus**: for real paths, `vim.cmd.tcd(new_branch_path)` (tab-local cd) or `vim.cmd.cd(new_branch_path)` (global cd), per `config.cwd_scope`. For BranchFS virtual roots, update plugin focus state and file-pickers to use the daemon-backed explorer; do not pretend `:cd` can target a non-file URI.
6. **Drive buffer refresh off the manifest.** For each `{ path = P, kind = K }`:
   - `K = 'modified'`: if a buffer is loaded at `<old>/P` and is clean, `winsaveview()` → `:edit! <new>/P` → `winrestview()` to load the new content while preserving cursor position. (Run as `vim.api.nvim_buf_call(bufnr, function() ... end)`.)
   - `K = 'added'`: no buffer to refresh; for any visible directory listing (`oil.nvim`, `:NvimTreeRefresh`, netrw) on the parent directory, fire a refresh hook.
   - `K = 'deleted'`: `:bdelete!` the buffer (or, with `config.keep_orphan_buffers = true`, set `b:agent_harbor_orphan = true` and surface in the statusline).
   - `K = 'tree-replaced'`: treat as `modified` for every loaded buffer under the subtree, plus a directory-listing refresh at the subtree root.
7. **Tear down and re-attach file watchers**: any `vim.uv.fs_event_start` handles registered under the old branch path are stopped and recreated as needed. Plugins that watch directly (e.g. `nvim-tree`, some LSP servers) get the `User AgentHarborRerooted` autocmd to do the same.
8. **Refresh git plugins**:
   - `gitsigns.refresh()` if loaded (also covered by the `User AgentHarborRerooted` autocmd for users who want to extend it).
   - `vim.cmd('silent! Git refresh')` for `vim-fugitive` if loaded.
   - `:Neogit refresh` for `neogit.nvim` if loaded.
9. **Synthesize LSP `workspace/didChangeWatchedFiles`** from the manifest for every attached client that advertises the corresponding capability — `vim.lsp.util.make_workspace_params` shapes match the manifest one-to-one. For clients that need a full restart, `:LspRestart` per known-bad client (a maintained allow-list); otherwise leave them in place.
10. **Pick up file-finder caches**: fire the `User AgentHarborRerooted` autocmd so `telescope.nvim`, `fzf-lua`, `mini.pick` users can hook in their cache-invalidation logic.
11. **Refresh transient buffers** — `compilation`-like outputs (quickfix lists, location lists, `:terminal` buffers) are _not_ re-rooted; their content reflects the outgoing branch and cannot be naively remapped. Quickfix is cleared with a notification; terminal buffers stay where they are (the user can open a new terminal with `<leader>as`).

### What is not attempted [status:proposed]

Same exclusions as the Emacs spec: no live in-process remapping of a fixed path; no migration of running shell/terminal processes across branches; no implicit refresh of all Neovim instances (this plugin acts on the current instance only).

### BranchFS protocol handlers [status:proposed]

The plugin registers URL handlers for `agent-harbor://branch/<bid>/...`,
`agent-harbor://snapshot/<sid>/...`, and base/diff variants:

- Neovim: `BufReadCmd`, `BufWriteCmd`, `FileReadCmd`, `FileWriteCmd`,
  `BufEnter`, and `BufDelete` autocmds dispatch to Lua BranchFS code.
- Vim 9 fallback: equivalent Vimscript autocmds call the REST helper layer.
- Directory browsing uses a small Agent Harbor explorer buffer rather than
  relying on netrw internals, but the user-visible semantics mirror netrw:
  list, open, create directory, delete, rename/move, and copy where the daemon
  grants capability.

Branch head buffers are writable and `:write` calls the BranchFS REST mutation
endpoints with expected-head metadata. Stale writes surface a conflict message
and leave the buffer modified. Snapshot/base/read-only share buffers set
`readonly` and reject writes.

### Cross-task file open [status:proposed]

When the user activates an `edited`/`read` card from a non-focused task:

- Default behaviour (`config.cross_task_files = 'preview'`): open the file as read-only in a floating window with a banner extmark `Read-only preview from task <id>`. For local branch paths this can read the real file directly; for snapshots, remote branches, or instances not rooted in the branch, the plugin uses an immutable BranchFS buffer populated from daemon reads.
- `'switch'`: re-root the tab to the foreign task, then open the file. If the branch is virtual, normal editing is backed by the BranchFS protocol handler.
- `'new-tab'`: create a new tab page, `:tcd` to the foreign task's branch, then open the file there.

Preview buffers are not primary workspaces. In Neovim they are read-only buffers with stable `agent-harbor://...` names and buffer-local metadata that records branch/snapshot identity for diff actions. Writable BranchFS buffers are primary edit buffers for remote/virtual branch heads, but full terminal, LSP root, and git-plugin parity still requires a real branch path by switching focus or opening a new tab/window when one exists.

## Git Plugin Integration [status:proposed]

The plugin does not bundle git UI; it integrates with what the user already has:

- **`gitsigns.nvim`**: the plugin's `setup()` registers an autocmd that calls `gitsigns.refresh()` on `User AgentHarborRerooted`. No further integration needed.
- **`vim-fugitive`**: the plugin checks for `:Git` and re-runs `:Git status` after re-rooting in tabs that previously had a fugitive buffer open.
- **`neogit.nvim`**: same pattern.

For the "agent's uncommitted edits" view (analogous to the VS Code spec's custom SCM provider): the plugin contributes a buffer `[agent-harbor://changes]` opened by `:AgentHarborChanges` (or `gd` in the side panel). The buffer lists the files the agent has modified on the task's AgentHarborFS branch and offers actions:

```
src/lex/tokenizer.rs      M   <CR> open  <Tab> diff  <C-c> checkpoint
src/lex/parser.rs         M
src/lex/peekable.rs       A
```

The checkpoint action prompts for a message and posts to `POST /api/v1/sessions/<id>/checkpoint`.

## URI Handling [status:proposed]

`agent-harbor://task/<id>` deep links route through `vim.ui.open` registration. On supported platforms (xdg-open / open / Windows shell), the OS-level `agent-harbor://` handler ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md)) invokes a small `ah open vim <url>` helper that calls `nvim --remote-expr "luaeval(...)"` on a running Neovim, or `nvim --listen $XDG_RUNTIME_DIR/nvim.sock` to attach.

The handler also accepts `agent-harbor://fs/branch/<bid>` and `agent-harbor://fs/snapshot/<sid>` URLs, with optional `?host=` and `?token=` query parameters for cross-machine imports per [Cross-Machine Branch Sharing](../AgentHarborFS/Cross-Machine-Branch-Sharing.md). For these the helper asks the daemon to ensure the identifier is reachable. If a local mount is available, it passes the resulting local path to `:tcd` / `:edit`; otherwise branch URLs open through writable BranchFS buffers and snapshot URLs open through immutable BranchFS buffers. The side panel surfaces a _Fetching branch…_ spinner while the daemon is materializing or lazy-fetching.

Inside Neovim, a `:AgentHarborGoto agent-harbor://task/<id>` command (autoloaded) parses the URL and switches focus; the same command handles `agent-harbor://fs/...` URLs by delegating to the daemon's import endpoint.

## Configuration

User configuration via `require('agent-harbor').setup({ ... })`. Defaults:

```lua
require('agent-harbor').setup({
  daemon = {
    url = nil,            -- auto-discover via PID file
    auto_start = true,
  },
  panel = {
    style = 'split',      -- 'split' | 'floating'
    side = 'right',       -- 'right' | 'left'
    width = 40,           -- columns
  },
  task_entry = {
    style = 'float',      -- 'float' | 'split'
  },
  on_switch_modified = 'prompt', -- 'prompt' | 'stash' | 'keep' | 'kill'
  new_instance_target = 'auto',  -- 'auto' | 'tab' | 'mux-pane' | 'mux-tab' | 'mux-window' | 'terminal-window'
  keep_orphan_buffers = false,
  cross_task_files = 'preview',  -- 'preview' | 'switch' | 'new-tab'
  cwd_scope = 'tab',             -- 'tab' | 'global'
  card_density = 'comfortable',  -- 'compact' | 'comfortable'
  auto_follow = true,
  voice = {
    mode = 'disabled',   -- 'disabled' | 'click-to-talk' | 'hold-to-talk' | 'always-on'
    record_program = nil, -- auto-detect: sox | arecord | rec
  },
  keymaps = {
    open_panel        = '<leader>ah',
    new_task          = '<leader>an',
    switch_task       = '<leader>at',
    reply             = '<leader>ar',
    open_agent_shell  = '<leader>as',
    open_in_webui     = '<leader>aw',
  },
  notifications = 'inline', -- 'silent' | 'inline' | 'notify' (uses vim.notify)
})
```

## Commands

| Command                         | Action                                                                                              |
| ------------------------------- | --------------------------------------------------------------------------------------------------- |
| `:AgentHarbor`                  | Open / focus the side panel.                                                                        |
| `:AgentHarborNew`               | Open the task-entry floating window.                                                                |
| `:AgentHarborGoto <id-or-url>`  | Focus a specific task (also handles `ah://...` URLs).                                               |
| `:AgentHarborSwitch`            | `vim.ui.select` of active tasks (focus in current tab).                                             |
| `:AgentHarborOpenNew [task-id]` | Open the given (or `vim.ui.select`-picked) task in a new instance via `config.new_instance_target`. |
| `:AgentHarborReply`             | Move focus to the reply input.                                                                      |
| `:AgentHarborShell`             | Terminal rooted at focused task's branch.                                                           |
| `:AgentHarborWebUI`             | Open focused task in browser WebUI.                                                                 |
| `:AgentHarborChanges`           | Open the "agent's uncommitted edits" buffer.                                                        |
| `:AgentHarborVoice <mode>`      | Set voice mode.                                                                                     |
| `:AgentHarborDaemon <subcmd>`   | Daemon controls; `<subcmd>` is one of `status`, `restart`, `logs`.                                  |

## Performance and Reliability

- **Cold start**: under 150 ms from `:AgentHarbor` invocation to first paint, on a warm Neovim. [status:proposed]
- **Idle CPU**: SSE filter dispatches in Lua; idle CPU is dominated by `curl`'s read loop and stays under 0.5 % on a quiet machine. [status:proposed]
- **Stress test**: 50 active tasks × 100 events per second sustained for 5 minutes; panel scrolling stays under 16 ms per frame using extmark-batched rendering. [status:proposed]
- **Reconnect**: SSE client reconnects with exponential backoff (1 s, 2, 4, 8, 16, capped at 30 s). Statusline indicator surfaces disconnected state. [status:proposed]

## Vim 9 Compatibility

A subset of features is supported under Vim 9 via the `autoload/agent_harbor.vim` shim:

- ✅ Side panel with the same layout (using `popup_create` for the panel as a Vim "popup window", or a regular vertical split).
- ✅ Active Tasks accordion and timeline rendering (text properties replace extmarks; layout is otherwise identical).
- ✅ Task focus + re-rooting (no `tcd`; falls back to `cd`).
- ✅ `gitsigns` / `fugitive` refresh on re-root.
- ❌ Task entry floating window — Vim 9's popup buffer model does not support modifiable popups well; falls back to a plain split.
- ❌ Voice input — relies on `vim.uv.spawn`, unavailable in Vim 9.
- ❌ Reply input floating overlay — same reason.
- ⚠️ SSE — works using `job_start({ 'curl', ... }, { out_cb })` but with worse backpressure characteristics than libuv.

Vim 9 users are expected to use the plugin primarily for _monitoring_ rather than _steering_ tasks. The full write path lives in Neovim. [status:proposed]

## Compatibility

- **Neovim**: 0.10+ (`vim.system`, `vim.fs.find`, `vim.lsp.util` extras, `nvim_set_decoration_provider`). [status:proposed]
- **Vim**: 9.0+ for the shim; restricted feature set as listed above. [status:proposed]
- **OS**: macOS 13+, Linux, Windows 10/11 (Windows requires `curl` on `PATH` — present by default on Win10 1803+).
- **Optional dependencies**: `nvim-lua/plenary.nvim` (preferred for REST), one of `gitsigns.nvim` / `vim-fugitive` / `neogit.nvim` for git integration, `nvim-notify` for non-blocking toasts.

## Testing Strategy

Three layers, mapping onto the structure documented in the [Editor Support testing architecture](Editor-Support.md#testing-architecture):

### Layer 1 — Headless ViewModel tests (TypeScript, Vitest) [status:proposed]

The shared `webui/shared/viewmodel/` package plus the Vim/Neovim-specific `ide-plugins/vim/viewmodel-src/` package are unit-tested in Vitest without any Neovim host. The Vim-specific ViewModels capture decision logic that has a Vim-flavoured shape but no Vim-only runtime dependency:

- `OnSwitchModifiedVM` — `prompt` / `stash` / `keep` / `kill` decision tree for dirty buffers.
- `RerootSequenceVM` — consumes the change manifest, produces an ordered list of `(buffer, action)` pairs the Lua dispatcher executes (`:edit!` / `:bdelete!` / `vim.api.nvim_buf_call(...)`).
- `NewInstanceTargetVM` — given `(host-mode, has-mux, mux-kind, has-multiple-tabs)` chooses between `tab` / `mux-pane` / `mux-tab` / `mux-window` / `terminal-window`.
- `LspRefreshPlanVM` — given the change manifest plus the set of attached LSP clients, decides for each client whether to send `workspace/didChangeWatchedFiles` or to restart the client.

Coverage target ≥ 90 %. Authored in TypeScript; emitted as generated Lua tables (via a small codegen step in the build) consumed by the runtime. The tests run in plain Node under Vitest, never load Neovim.

### Layer 2 — Scenario-driven end-to-end tests with `tui-testing` [status:proposed]

The MVP test framework for layer 2 is the in-repo **[`tui-testing`](../../crates/tui-testing/)** crate spawning `nvim --listen <socket> -u tests/minimal_init.lua` (or `vim --not-a-term --servername VIMTEST` for the Vim 9 path) in a controlled PTY, driven by **scenario YAML files** loaded into the [`LlmMockServer`](../../crates/llm-api-proxy/) — mirroring the project's [Unified E2E pattern](../../tests/unified-e2e/Unified-E2E-Test-Design.md). The PTY gives deterministic input and a vt100-parsed screen; the Neovim listen socket (or Vim's `--servername`) gives a structural side-channel via `nvim --remote-expr` / `nvim_eval`. The harness starts a real `ah webui` daemon plus a real `LlmMockServer` plus optional fleet executors, posts one kick-off prompt, and then only drives the editor and asserts on the rendered surface.

#### Shared infrastructure with the Emacs extension

The agent-harbor side panel renders to a monospaced terminal grid; **the visible content is identical to what the Emacs extension renders in its side window** (status glyphs, task rows, fold state, activity-card layout, reply overlay — all the same characters in the same grid positions, modulo per-host theme color). Page objects that parse the grid into structured assertions are therefore shared between the two editors in **`tests/ide-e2e/harness/`** — see the [Emacs PRD](Emacs-Extension-PRD.md#testing-strategy) for the full crate layout and the `EditorHost` trait. Cliffs notes:

- `tests/ide-e2e/harness/src/page_objects/` — `SidePanel`, `HeaderRow`, `ActiveTasksSection`, `FocusedTaskHeader`, `ActivityTimeline`, `ActivityCard`, `TaskEntryView`, `ReplyOverlay`, `Notifications`. All take `&mut dyn EditorHost`.
- `tests/ide-e2e/harness/src/host/editor_host.rs` — `EditorHost` trait with `keys()`, `execute()`, `eval()`, `screen()`, `normalized_screen()`.
- `tests/ide-e2e/harness/src/harness/` — `ScenarioHarness` that wraps `ah webui` + `LlmMockServer` + executors.

Adding a page-object enhancement benefits both Emacs and Vim from the same code change; a regression caught in one editor is automatically guarded against in the other.

#### Per-editor crate

```
tests/ide-e2e/vim/
├── Cargo.toml                          # depends on the tests/ide-e2e/harness crate
├── src/
│   ├── neovim_host.rs                  # NeovimHost — implements EditorHost via tui-testing PTY +
│   │                                   # a UNIX-socket RPC channel (nvim --listen) for nvim_eval
│   └── vim9_host.rs                    # Vim9Host — same shape, --servername + --remote-expr
├── tests/
│   ├── smoke.rs                        # :AgentHarbor opens panel, statusline reports daemon
│   ├── scenario_single_task.rs         # scenarios/single-task-impl-then-review.yaml
│   ├── scenario_feedback_immediate.rs  # scenarios/feedback-request-immediate-response.yaml
│   ├── scenario_feedback_delayed.rs    # scenarios/feedback-request-delayed-response.yaml
│   ├── scenario_presence_change.rs     # scenarios/presence-change-mid-task.yaml
│   ├── scenario_two_milestone_fleet.rs # scenarios/two-milestone-with-fleet.yaml
│   ├── scenario_branch_switch.rs       # scenarios/branch-switch-with-change-manifest.yaml
│   ├── scenario_cross_task_preview.rs  # scenarios/cross-task-preview.yaml
│   ├── scenario_remote_import.rs       # scenarios/remote-branch-import.yaml
│   ├── gitsigns_integration.rs         # No scenario — pure plugin-integration test
│   ├── neogit_integration.rs
│   ├── fugitive_integration.rs
│   └── vim9_fallback.rs                # Vim 9 reduced-feature path
└── fixtures/
    └── init/                            # minimal_init.lua variants (vanilla, +gitsigns, +fugitive, +neogit)
```

Each scenario test is small because the harness does the heavy lifting:

```rust
#[scenario_test("scenarios/branch-switch-with-change-manifest.yaml")]
async fn neovim_re_roots_on_focus_and_runs_graceful_refresh(
    harness: ScenarioHarness,
) -> Result<()> {
    let mut nvim = NeovimHost::spawn(&harness, "fixtures/init/vanilla.lua").await?;

    nvim.execute("AgentHarbor").await?;
    let panel = SidePanel::parse(&mut nvim).await?;
    panel.accordion.wait_for_task_count(&mut nvim, 2, Duration::from_secs(5)).await?;

    // The scenario seeded two branches with overlapping file edits
    panel.accordion.task(&mut nvim, "task-b").await?.focus(&mut nvim).await?;
    let cwd: String = nvim.eval("getcwd()").await?;
    assert!(cwd.ends_with("/branches/task-b"));

    // The scenario emits an open-file card under task-b mid-test; assert the right buffer was opened
    let card = panel.timeline.wait_for_card(
        &mut nvim,
        |c| matches!(c.kind, CardKind::Edited) && c.summary.contains("parser.rs"),
        Duration::from_secs(10),
    ).await?;

    // Visual regression
    insta::assert_snapshot!(nvim.normalized_screen());

    Ok(())
}
```

Parsing strategy per surface (same as the shared crate documents):

- **Accordion fold / task rows** — RPC-first. The plugin exposes a test-mode helper `require('agent-harbor.test').side_panel_state()` returning a Lua table; `NeovimHost::eval` calls it and the shared page object deserializes the result. Sidesteps extmark parsing and is fast.
- **Timeline cards** — hybrid. Card structure comes from RPC (`agent-harbor.test.timeline_state()`); the highlight-bearing summary line is asserted against the vt100 screen so extmark virtual-text rendering regressions are caught.
- **Floating windows** (task entry, reply overlay) — RPC for window geometry (`nvim_win_get_config`) and buffer content (`nvim_buf_get_lines`); vt100 screen for the rendered border characters and padding.
- **Statusline / cmdline** — vt100. User-visible strings; warrant golden snapshots.

#### Vim 9 fallback

The Vim 9 host (`Vim9Host` in the per-editor crate) reuses the shared page objects with a different `EditorHost` adapter: `keys()` via PTY, `execute()` via `:Ex` commands fed through PTY, `eval()` via `vim --servername VIMTEST --remote-expr`. The shared page-object code is unchanged. Vim 9 scenarios live in `tests/vim9_fallback.rs` and only assert against features supported under Vim 9 per the spec's feature matrix (read path + reroot, no task entry / reply / voice).

#### Scenario authoring

Scenarios live in `tests/ide-e2e/scenarios/` and are shared with Emacs and VS Code (see the [Editor Support testing architecture](Editor-Support.md#layer-2--scenario-driven-host-integration-tests-statusproposed)). Adding a scenario benefits all three editors.

#### CI integration

- `just ide-test-vim-smoke` runs `tests/smoke.rs` plus the first scenario on every PR. Target wall-clock under 60 s.
- `just ide-test-vim-ui` runs the full scenario suite on every PR. Target wall-clock under 6 min.
- Matrix: Neovim 0.10 stable, Neovim 0.11 stable, Neovim nightly (allowed to fail), Vim 9 latest (Vim 9 specs only).
- Plugin-integration variants are alternate init files in `fixtures/init/` — same page objects, different `runtimepath`.

### Layer 3 — End-to-end against the real daemon [status:proposed]

Same Layer-2 page objects, replacing the mock daemon with a real `ah webui --background`. Runs nightly. Verifies the wire-protocol contract.

### Manual checklist

A `tests/manual.md` covers visual layout in light/dark colorschemes (a `tui-testing` regression set covers a representative subset, but exhaustive theme coverage is manual), the three supported git plugins under real workflows, Vim 9 fallback paths, and behaviour under non-mainstream terminal emulators. Run pre-release.

## Packaging and Distribution

The plugin is published to **`agent-harbor/agent-harbor.nvim`**, a generated
mirror of `ide-plugins/nvim/` in this monorepo. A plugin manager asked to
install from the monorepo clones all of it — hundreds of megabytes of Rust, a
web UI and VM recipes — to put a few tens of kilobytes on the runtime path, so
the mirror is the delivery artifact and the monorepo stays the single source of
truth. See [`ide-plugins/mirrors/README.md`](../../ide-plugins/mirrors/README.md)
for the mechanism and `scripts/ide-publish-editor-mirrors.cjs` for the
publisher.

- **Plugin managers**: `lazy.nvim`, `packer.nvim`, `vim-plug` and `rocks.nvim`
  install from the mirror. The directory layout is the standard Neovim/Vim
  layout, so no glue is required. [status:implemented]
- **Release tags**: a `v*` tag on the monorepo publishes both editor mirrors
  and tags each with the release version, which is what `lazy.nvim`'s
  `version = "*"` resolves against. [status:implemented]
- **Nix**: `nix build .#agent-harbor-nvim` builds the plugin with
  `vimUtils.buildVimPlugin` from the same fileset the publisher copies, for
  `programs.neovim.plugins` in a home-manager configuration.
  [status:implemented]
- **Vimdoc**: the plugin ships `doc/agent-harbor.txt`, so `:help agent-harbor`
  is the offline reference. [status:implemented]
- **Bundled with `ah`**: `ah editor install vim` detects `lazy.nvim`,
  `packer.nvim`, and `vim-plug` from the selected config file and writes an
  Agent Harbor managed block after confirmation. For noninteractive installs
  and tests, `--manager`, `--config`, `--plugin-dir`, `--install-dir`, and
  `--force` make the write target explicit. If no manager is detected, the
  command installs the local plugin directory into
  `vim.fn.stdpath('data') .. '/site/pack/agent-harbor/start/agent-harbor.nvim'`.
  [status:implemented]
- **Vim 9**: the same mirror; Vim 9 users add `autoload/` to `runtimepath`
  (already standard). [status:proposed]

### Version coupling

The plugin and `ah` are published from one tag and carry the same version, but
a user installs them separately — plugin through a plugin manager, `ah` through
Homebrew, a tarball or Nix — so they drift. The failure drift produces is
silent: `/`, `~` and `@` completion in a task prompt returns nothing because
`ah autocomplete --json` is missing or too old.

- `require("agent-harbor.version").version` — the published version, or
  `0.0.0-dev` in a monorepo checkout. Stamped at publish; there is no release
  version to name in the monorepo. [status:implemented]
- `require("agent-harbor.version").ah_min` — the oldest `ah` release providing
  every CLI surface the plugin calls. Maintained by hand, with the reason
  recorded beside it, because only a human knows which surfaces are load-
  bearing. [status:implemented]
- `:checkhealth agent-harbor` reports the Neovim version against the floor,
  the plugin version, whether `ah` is present and new enough, whether
  `ah autocomplete` exists, and the daemon state. A disconnected daemon is a
  warning, not an error: the plugin starts it on demand.
  [status:implemented]
- The publisher refuses to publish a version below the declared floor, a
  combination no `ah` release can satisfy. [status:implemented]

### Installation snippets

`ah editor install vim` is the preferred path because it refuses
Nix-store/read-only config targets and asks before writing unless `--force` is
supplied:

```bash
ah editor install vim
ah editor install vim --manager lazy --config ~/.config/nvim/init.lua --force
ah editor install vim --manager native-pack --plugin-dir /path/to/agent-harbor/ide-plugins/nvim --force
```

Manual `lazy.nvim` install:

```lua
{
  "agent-harbor/agent-harbor.nvim",
  version = "*", -- latest release tag; omit to track the default branch
  cmd = { "AgentHarbor", "AgentHarborNew", "AgentHarborChanges", "AgentHarborReply" },
  ft = "agent-harbor-task-prompt",
  -- The ftdetect rule that recognises an `ah` prompt file only runs once the
  -- plugin is loaded, so loading on the file patterns too is what makes
  -- `ah task` open its scratch file with completion already live.
  event = { "BufReadPre *.ahtask", "BufReadPre *.ahplan" },
  opts = {},
}
```

Manual `packer.nvim` install:

```lua
use {
  "agent-harbor/agent-harbor.nvim",
  config = function()
    require("agent-harbor").setup({})
  end,
}
```

Manual `vim-plug` install:

```vim
Plug 'agent-harbor/agent-harbor.nvim'
lua require('agent-harbor').setup({})
```

`rocks.nvim`, from the rockspec the mirror ships at its root:

```vim
:Rocks install agent-harbor.nvim
```

Manual native package install from a source checkout:

```bash
mkdir -p ~/.local/share/nvim/site/pack/agent-harbor/start
cp -R /path/to/agent-harbor/ide-plugins/nvim \
  ~/.local/share/nvim/site/pack/agent-harbor/start/agent-harbor.nvim
```

## Milestones (initial)

| #   | Milestone                                          | Notes                                                  |
| --- | -------------------------------------------------- | ------------------------------------------------------ |
| 1   | REST + SSE clients + daemon discovery (no UI).     | Verifies wire protocol.                                |
| 2   | Side panel + accordion (read-only).                | Standalone deliverable.                                |
| 3   | Activity timeline rendering.                       | Pure read path.                                        |
| 4   | Task-entry floating window.                        | First write-path interaction.                          |
| 5   | Reply input + voice.                               | Voice optional.                                        |
| 6   | Workspace re-rooting (CWD + buffer refresh).       | The subtle one; needs the prompt for modified buffers. |
| 7   | Git plugin bridges (gitsigns / fugitive / neogit). | Autocmd-driven.                                        |
| 8   | URI handler.                                       | Round-trips with the OS-level `ah://` handler.         |
| 9   | Vim 9 shim with reduced feature set.               | Phase 2.                                               |
| 10  | Plugin-manager docs + bundling.                    | Phase 2.                                               |

## Risks

| Risk                                                                               | Likelihood    | Impact | Mitigation                                                                                                                                                                      |
| ---------------------------------------------------------------------------------- | ------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `vim.system` semantics change between Neovim minor versions.                       | Low           | Medium | Pin a min `0.10`; CI against `stable` and `nightly`.                                                                                                                            |
| SSE via `curl` subprocess is flaky on Windows.                                     | Medium        | Medium | Test on Windows in CI; fall back to long-polling if needed.                                                                                                                     |
| Re-rooting trashes a buffer with unsaved changes.                                  | Medium        | High   | Default `'prompt'`; never silently `:edit!` modified buffers.                                                                                                                   |
| Each major git plugin has a different "refresh me" API.                            | High          | Low    | Use per-plugin autocmd bridges; default no-op when plugin absent.                                                                                                               |
| `vim.ui.select` ergonomics differ across pickers (`telescope`, `fzf-lua`, native). | Medium        | Low    | Use the user's configured picker; document expected behaviour.                                                                                                                  |
| Vim 9 popup buffer limitations break the task-entry UX.                            | Confirmed gap | Medium | Document Vim 9 as read-mostly; full write path is Neovim-only. The `$EDITOR` task-prompt mode is the exception: it needs only `system()` and `json_decode()`, so Vim 9 gets it. |

## Open Questions

1. [status:open] Should the side panel default to a fixed-width vertical split or a right-edge floating window? Vertical split matches `NvimTree`/`oil.nvim` idioms; floating gives a cleaner separation but less integration with other splits. Leaning split.
2. [status:open] When the user has multiple tabs, should re-rooting `:tcd` only the current tab (default) or every tab whose CWD matches the outgoing branch? Latter is more correct for power users.
3. [status:open] Should the plugin auto-detect `oil.nvim` and refresh open oil buffers on re-root, the same way it does for `gitsigns`?
4. [status:open] What is the right scope for terminal buffer handling? Closing them on re-root surprises users; leaving them open means stale CWDs. A _banner extmark_ on stale terminals is a compromise worth prototyping.
5. [status:open] How does `:AgentHarborGoto` interact with running Neovim instances? If there are several, which one wins? Likely: the most recently focused, identifiable via `$NVIM_LISTEN_ADDRESS` and tracked by the daemon.
