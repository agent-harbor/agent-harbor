# Spec-vs-implementation audit: ah-misc part 1/7 (Editor-Support), 2026-12-10

Cloud task `audit-ah-misc-p1`, group `ah-misc`, part 1 of 7. The task title
lists "Editor-Support, FS-Snapshots, Nix-Devcontainer, REST-Service,
VM-Orchestration, Formal, Schemas"; its scope list names only the four
`specs/Editor-Support/` documents, and only those were audited.

## SHAs read

| Repository | Ref | SHA |
| --- | --- | --- |
| agent-harbor/agent-harbor | `origin/agents` at start (specs and code) | `e6e2e741a2737f44754b779569f06912d4ad78c5` (cited `@e6e2e741a2`) |

Every `path:line` below is at `e6e2e741a2` unless it says otherwise. Method:
code reading, `rg`, `git log`, `git blame` over a detached worktree at that
tip. Nothing was built or run. Each finding was checked against `issues/` at
the current tip, `git log -S` over `issues/`, `milestones/Editor-Support/`,
`milestones/2026-11-25-Spec-Review-Campaign*`, `*.status.md`, `docs/audits/`
and the `issues/` of every `origin/audit/*` branch.

Classes: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

## How the status markers were read

All four documents say `status: proposed` in their front matter, and most
sections carry `[status:proposed]`; a few carry `[status:implemented]` or
`[status:open]`. The plan `milestones/Editor-Support/Editor-Support.milestones.org`
marks 47 of its 57 milestones `completed` (M23, M46, M47, M48
`partially_completed`; M34, M35, M37, M38 `superseded`; M42, M43 `blocked`).

Rule applied: a gap in a `[status:implemented]` section, or in a
`[status:proposed]` section whose deliverable a `completed` milestone claims
with a `[X]` line, is fileable (the proposed marker is then a stale Status
line, listed below). A gap in a proposed section that no completed milestone
claims is recorded here only. This reading is itself a question for the
owner (see Questions).

## Per-document results

| Document | Lines | Read | Checked | IMPL | DIFFERS | MISSING | UNSPEC | CONTRA | Filed |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `specs/Editor-Support/Editor-Support.md` | 266 | in full | 36 | 26 | 6 | 3 | 0 | 1 | 2 |
| `specs/Editor-Support/Emacs-Extension-PRD.md` | 736 | pending | | | | | | | |
| `specs/Editor-Support/VS-Code-Extension-PRD.md` | 830 | in full | ~194 | 87 | 48 | 54 | see below | 5 | 6 |
| `specs/Editor-Support/Vim-Extension-PRD.md` | 790 | pending | | | | | | | |

### specs/Editor-Support/Editor-Support.md (read in full, lines 1-266)

Filed:

| Spec | Statement | Class | Code | Issue |
| --- | --- | --- | --- | --- |
| `:43` | Each client shows `resuming <id>…` while a resume is in flight and refuses a second resume of that task [status:implemented] | DIFFERS (VS Code only) | `ide-plugins/vscode/src/chat-sessions.ts:677` (`resumeCommand`), `ide-plugins/vscode/src/session-state.ts:359` (`resumeTaskGroup`): no in-flight state; Emacs/Neovim/Vim have it | `issues/2026-12-10-the-vs-code-resume-command-sends-a-second-resume-of-a-task-whose-resume-is-in-flight-and-never-shows-it-resuming.org` |
| `:127`, `:129` | New-instance commands `agentHarbor.openTaskInNewInstance` / `M-x agent-harbor-open-in-new-frame`, and `emacsclient -e '(agent-harbor-open-task "<id>")'` | CONTRADICTS (Emacs PRD `:104`, `:451`; VS Code PRD `:516`) + MISSING in code | `ide-plugins/emacs/agent-harbor-mux.el:142` (`agent-harbor-open-in-new-instance`); `ide-plugins/vscode/package.json:74-112` (no such command) | `issues/2026-12-10-the-editor-support-overview-names-open-in-new-instance-commands-that-neither-its-sibling-prds-nor-the-plugins-have.org` |

Implemented as specified (26):

- `:42` [status:implemented] Stopped / Interrupted are their own states and
  resumable, never failures: VS Code `chatStatusKind` / `dormantStateLabel` /
  `isSessionResumable` (`ide-plugins/vscode/src/session-state.ts:195-249`);
  Emacs faces `agent-harbor-status-stopped` / `-interrupted`
  (`ide-plugins/emacs/agent-harbor-faces.el:53,58`,
  `agent-harbor-sidebar--status-face`, `agent-harbor-sidebar.el:183`);
  Neovim `AgentHarborStatusStopped` / `AgentHarborStatusInterrupted`
  (`ide-plugins/nvim/lua/agent-harbor/highlights.lua:28-29`, `panel.lua:245`);
  Vim 9 (`ide-plugins/nvim/autoload/agent_harbor.vim:784-786,977-978`).
- `:42` an explicit `resumable` boolean decides: `isSessionResumable`
  (`session-state.ts:245`), `agent-harbor-sidebar--session-resumable-p`
  (`agent-harbor-sidebar.el:191`).
- `:43` [status:implemented] resume sends `POST /api/v1/sessions/{id}/resume`
  for the newest resumable session and refuses with no request:
  `resumeTaskGroup`, `agent-harbor-sidebar-resume-session`
  (`agent-harbor-sidebar.el:1708`), `panel.lua:1970-2003`,
  `agent_harbor.vim:1375-1433`.
- `:43` newest first by `startedAt`, else `createdAt`, ties by id:
  `sessionsNewestFirst` (`session-state.ts:179`),
  `agent-harbor-sidebar--sessions-newest-first` (`agent-harbor-sidebar.el:267`).
- `:43` live statuses: `LIVE_STATUSES` (`session-state.ts:127`),
  `agent-harbor-sidebar--live-statuses` (`agent-harbor-sidebar.el:171`),
  `panel.lua:223`, `agent_harbor.vim:714` (each a superset adding
  `in_progress`, `needs_input`, `waiting_for_input`, `blocked`, the spec's
  "waiting for input").
- `:43` a task with a resumable session shows that session's status:
  `taskGroupStatus` (`session-state.ts:261`), `agent-harbor-sidebar--task-status`
  (`agent-harbor-sidebar.el:205`).
- `:43` non-blocking send (Emacs `url-retrieve`
  `agent-harbor-rest-resume-session-async`, `agent-harbor-rest.el:641-678`;
  Neovim `vim.system` exit callback; Vim `job_start`), 90 s
  (`RESUME_TIMEOUT_MS`, `agent-harbor-rest-resume-timeout`,
  `rest.lua:629`, `agent_harbor.vim:1370`) and the "stopped waiting … may not
  have finished" message (`resumeOutcomeMessage`, `session-state.ts:386`).
- `:43` timeout read from curl exit 28 or the client's own timer
  (`rest.lua:643`, `agent_harbor.vim:1464`; Emacs timer).
- `:43` in-flight label and refusal in Emacs, Neovim and Vim 9
  (`agent-harbor-sidebar.el:308,1726`; `panel.lua:648,1970`;
  `agent_harbor.vim:866,1387`).
- `:43` paused / pausing: no `ChatSessionStatus`, `Paused` / `Pausing` in the
  description, blocks a sibling (`PAUSE_LABELS`, `session-state.ts:117`).
- `:43` VS Code `agentHarbor.chatSessions.resume` in `chat/chatSessions` and
  the palette with a quick-pick (`ide-plugins/vscode/package.json:104-112`,
  `chat-sessions.ts:541,677-700`); webview Resume button
  (`ide-plugins/vscode/src/webview/task-status.tsx:50-80`,
  `webview-host.ts:383`).
- `:43` Emacs `R` and `[Resume]` (`agent-harbor-sidebar.el:117,1264-1275`);
  Neovim `C`, `:AgentHarborResume`, `[Resume]` line
  (`ide-plugins/nvim/ftplugin/agent-harbor.lua:32`,
  `lua/agent-harbor/init.lua:63`, `panel.lua:1512`); Vim 9
  `:AgentHarborResume` (`ide-plugins/nvim/plugin/agent_harbor.vim:13`).
- `:45` [status:implemented] task-prompt mode on the scratch file with `/`,
  `~`, `@` completion from `ah autocomplete --json`
  (`ide-plugins/emacs/agent-harbor-task-prompt.el:144-172`,
  `ide-plugins/nvim/ftdetect/agent-harbor-task-prompt.vim`,
  `lua/agent-harbor/task-prompt.lua`). The scratch-file naming is
  `specs/CLI/task.md`'s (out of scope).
- `:49` `ah` as completion authority (same symbols).
- `:50` VS Code uses `@agent-harbor/rest-client` and `@agent-harbor/sse-client`
  (`ide-plugins/vscode/package.json:298-299`).
- `:51` PID-file discovery and daemon auto-start
  (`ide-plugins/vscode/src/daemon-discovery.ts`, `AutoStartOptions`;
  `ide-plugins/emacs/agent-harbor-daemon.el:47,77-112,184`;
  `lua/agent-harbor/daemon.lua:53`). Per-editor defaults are the PRDs'
  business (see their sections).
- `:54`, `:82-98` `sandbox-retarget` answers `410 Gone` with the documented
  type, title and detail (`sandbox_retarget`,
  `crates/ah-rest-server/src/handlers/editor_support.rs:38,153`;
  `ServerError::Gone`, `crates/ah-rest-server/src/error.rs:653`);
  `POST …/sandbox-diff` returns `retarget_status: not-requested`
  (`sandbox_diff`, `editor_support.rs:132-149`; route
  `crates/ah-rest-server/src/server.rs:2592`); change kinds include
  `tree-replaced` (`EditorChangeKind::TreeReplaced`).
- `:56` every extension handles `agent-harbor://fs/...` and asks for
  `materializationMode: "full-ahr"` (`ide-plugins/vscode/src/uri-handler.ts:391`,
  `ide-plugins/emacs/agent-harbor-uri.el:226`,
  `ide-plugins/nvim/lua/agent-harbor/uri.lua:237`; route
  `server.rs:2365`).
- `:125` VS Code new window via `vscode.openFolder(..., { forceNewWindow: true })`
  (`ide-plugins/vscode/src/window-broker.ts:147`).
- `:126` Vim/Neovim route through the AH mux helper
  (`ah editor-mux open-new`, `lua/agent-harbor/mux.lua:181-203`).
- `:127` Emacs GUI frame / mux route (`agent-harbor-mux--open-gui-frame`,
  `agent-harbor-mux--call-cli`, `agent-harbor-mux.el:107-140`).
- `:155-161` Layer 2 harness: real daemon with per-test `XDG_DATA_HOME` and
  PID file, `LlmMockServer`
  (`tests/ide-e2e/harness/src/harness/daemon.rs:98-143`,
  `harness/llm_mock.rs:24`, `scenario_harness.rs:73`).
- `:165-176` all eight named scenarios exist in `tests/ide-e2e/scenarios/`
  (plus three more).
- `:185-186` `ScenarioHarness` crate and `EditorHost` adapters
  (`tests/ide-e2e/harness/src/host/editor_host.rs:17`,
  `src/page_objects/mod.rs`, M17).
- `:229-235` macOS has no live in-window retarget (M36 decision record,
  completed); the retarget route is retired (M52).
- `:246` `single-window-live-retarget` deprecated and aliased to
  `protocol-branch-workspace` (`ide-plugins/vscode/package.json:189-192`,
  `webview-host.ts:513-522`).

Not filed (proposed and not claimed by a completed milestone, or cosmetic):

| Spec | Statement | Class | Evidence |
| --- | --- | --- | --- |
| `:126` | mux window title `task-<id>` | DIFFERS (cosmetic) | Neovim and Emacs pass `--title "AH <id>"` (`mux.lua:191-192`, `agent-harbor-mux.el:154`) |
| `:139` [proposed] | shared VMs `SessionListVM`, `FocusedTaskVM`, `BranchFocusVM` | DIFFERS | not in `webui/shared/src/viewmodel/` (it has `active-tasks-accordion-vm.ts`, `activity-timeline-vm.ts`, `reply-input-vm.ts`, `modified-files-vm.ts`, `draft-card-vm.ts`); M0/M3 claim no such names as deliverables |
| `:140` [proposed] | editor VMs under `ide-plugins/vscode/src/viewmodel/`, `viewmodel-emacs/`, `viewmodel-vim/` | DIFFERS | `WorkspaceFoldersVM` lives in `ide-plugins/vscode/src/workspace-folders.ts`; the other directories do not exist |
| `:142` [proposed] | `just ide-test-shared` | MISSING | no such recipe in `Justfile` (`git log -S'ide-test-shared'` finds only the spec commit 77b30f20a3); the plan claims none |
| `:144-147` [proposed] | TS → Elisp/Lua codegen and a Node/Bun behaviour sidecar | MISSING | the Emacs and Lua plugins are hand-written; the plan names the technology (`Editor-Support.milestones.org:118-126`) but no deliverable |
| `:180` [proposed] | Layer 3 nightly real-LLM rerun | MISSING | no CI job; no milestone deliverable |
| `:185` | TS harness counterpart drives the Rust harness through a JSON-RPC wrapper | DIFFERS | `ide-plugins/vscode/test/wdio/helpers/scenario.ts` spawns the daemon and builds binaries itself (`spawn`, `cargo build`, lines 227, 923) |
| `:187` | VS Code page objects at `ide-plugins/vscode/test/wdio/page-objects/` | DIFFERS | the directory does not exist; helpers live in `test/wdio/helpers/` (see the VS Code PRD rows) |

Delegated to the per-editor PRD sections (same requirement, stated in
detail there): `:35-39` sidebar anatomy, `:40` workspace coupling, `:41`
task entry, `:44` feedback responses, `:100-107` change-kind mapping, `:53`
and `:64-66` the BranchFS protocol forms.

Out of scope here: `:52` AgentHarborFS real branch paths (ah-ahfs);
`:55` mux adapter behaviour (ah-tmux); `:51` PID-file format
(`specs/Agent-Harbor-GUI.md`, ah-top).

### specs/Editor-Support/VS-Code-Extension-PRD.md (read in full, lines 1-830)

Read in two halves (1-462 and 463-830), each by an Opus sub-agent at high
effort; every filed finding below was re-checked against the code by the
coordinator. Lines 783-830 (Milestones, Risks, Open Questions) were read as
context, not as requirements. Sections without a marker inherit the front
matter's `status: proposed`. About 200 statements were checked: IMPLEMENTED
87, DIFFERS 48, MISSING 54, CONTRADICTS 5, plus UNSPECIFIED below; most
DIFFERS / MISSING sit in proposed sections that no completed milestone
claims, and are listed, not filed.

Filed (re-verified at `e6e2e741a2`):

| Spec | Statement | Class | Code | Claimed by | Issue |
| --- | --- | --- | --- | --- | --- |
| `:526-530` | handler at `vscode://agent-harbor.agent-harbor/open` with `?task=`, `?branch=`, `?snapshot=` | DIFFERS | `ide-plugins/vscode/src/uri-handler.ts:156-168` (`routeFromExtensionUri`, only `?url=`); id `agent-harbor.agent-harbor-vscode-extension` (`package.json:2,6`) | M24 `:1221` | `issues/2026-12-10-the-vs-code-uri-handler-answers-a-different-extension-id-and-query-form-than-the-vs-code-prd-documents.org` |
| `:253`, `:497`, `:812` | `sidebar.surface` default `both` / `both` / `webview`; value `chat-only` | CONTRADICTS | `package.json:194-204` default `webview`; `chat-sessions.ts:120-124` (`sidebarSurface`) | M26 `:1309` | `issues/2026-12-10-the-vs-code-prd-gives-three-different-defaults-for-the-sidebar-surface-setting.org` |
| `:107`, `:432` | "Open in new window" always available regardless of `workspaceMode` | DIFFERS | `webview-host.ts:509-511` (`focusOrOpenTaskBranch` routes multi-root first), `workspace-folders.ts:187-223` (`focusTaskBranch` ignores `forceNewWindow`) | M8 `:573` | `issues/2026-12-10-in-multi-root-mode-the-vs-code-open-in-new-window-row-action-adds-a-workspace-folder-instead.org` |
| `:426` | per-folder `terminal.integrated.cwd` contribution | MISSING | nothing writes `terminal.integrated.*` in `ide-plugins/vscode/src/` | M25 `:1262` | `issues/2026-12-10-vs-code-multi-root-mode-contributes-no-per-folder-terminal-cwd-so-every-new-terminal-asks-for-a-folder.org` |
| `:130`, `:501` | click-to-talk, hold-to-talk, always-on voice modes | DIFFERS | `webview/index.tsx:1303-1346` (`recordVoiceBlob`, fixed 1600 ms), `:1755-1762` (click only), `:1364-1387` (one chunk) | M27 `:1334,1344,1350` | `issues/2026-12-10-vs-code-hold-to-talk-and-always-on-voice-are-a-fixed-1-6-second-click-recording.org` |
| `:501` | `voiceInput.mode` default `disabled` (also Emacs `:436`, Vim `:463`) | DIFFERS | `package.json:207` `click-to-talk` | M27 | `issues/2026-12-10-all-three-editor-plugins-default-voice-input-to-click-to-talk-where-their-prds-say-disabled.org` |

The resume rows (`:237-239`, [status:implemented]) are IMPLEMENTED
(`session-state.ts`, `chat-sessions.ts:676-725`, `task-status.tsx:33-79`);
the overview's in-flight rule that VS Code misses is filed under
Editor-Support.md.

Not filed, claimed by a completed milestone but over the cap or minor
(see "Extra gaps over the caps"):

| Spec | Statement | Class | Code | Claimed by |
| --- | --- | --- | --- | --- |
| `:530-531`, `:537` | snapshots open as read-only preview; `?path=` reveals a path; preview instead of replacing the window | DIFFERS / MISSING | `uri-handler.ts:79-81` (no `path`), `:416`, `:476-484` (`replaceWorkspaceRoot` replaces every folder) | M24, M31 `:1528` (fs forms; the preview and `path=` details are not claimed) |
| `:536` | "The webview shows a _Fetching branch…_ placeholder" | DIFFERS (location) | `uri-handler.ts:404-411` (a notification progress, not the webview) | M31 `:1528-1529` |
| `:779` | minimum engine `^1.95.0` | DIFFERS (spec stale) | `package.json:18-19` `^1.107.0` since 288d52fb60 | M4 `:402` |
| `:11`, `:120`, `:155`, `:197` | the webview renders the WebUI's `<ActivityTimeline>` and `<DraftTaskCard>` components | DIFFERS + CONTRADICTS | `webview/index.tsx:6-32` imports VMs only, draws its own cards (`:1681-1703`) and form (`:1809-1915`); `specs/Design-System/WebUI/activity-feed-gui.md:1002-1008` (FST-B-56) deletes `ActivityTimeline` | M5 `:446-447`, M6 `:488` |
| `:39`, `:56`, `:175` | deep link scheme `ah://` | CONTRADICTS (`:396`, `:526`, and `specs/Handling-AH-URL-Scheme.md:3` use `agent-harbor://`) | `uri-handler.ts:64` rejects `ah:` | M24 |
| `:205` | exact CSP string | DIFFERS (code is stricter: no `cspSource` in `script-src`, no `'unsafe-inline'`, no `https:` images; adds `connect-src 'none'`, `frame-ancestors 'none'`) | `webview-host.ts:239-249` | M5 `:449` (CSP with nonce, satisfied) |
| `:400-401` | snapshot URLs always open read-only protocol resources | DIFFERS (spec stale) | `uri-handler.ts:383-439` opens the import mount as `file://` | M55 `:3343` claims the code's behaviour |
| `:449` | preview banner text "Read-only preview from Task B." | DIFFERS (wording) | `agentharborfs.ts:102-106` CodeLens text | M22 `:1138` |
| `:469` | SCM group label "task-B (refactor parser)" | DIFFERS (cosmetic) | `scm.ts:669` `Agent Harbor: <id>` | M21 |
| `:486` | Agent shell "Routed through `POST /api/v1/sessions/<id>/terminal` (existing endpoint)" | CONTRADICTS (`specs/REST-Service/API.md:1828` and `crates/ah-rest-server/src/server.rs:2902` serve `GET`/WS) | the command does not exist | not claimed ([status:proposed]) |

Ledger only, proposed and not claimed by a completed milestone (MISSING
unless noted):

- Commands & Keybindings (`:507-522`): of ten commands only
  `agentHarbor.chatSessions.resume` exists as named;
  `agentHarbor.focusSidebar` exists as `agentHarbor.sidebar.focus`
  (`package.json:84`). `newTask`, `switchTask`, `openTaskInNewWindow`,
  `replyToFocusedTask`, `openInWebUI`, `openAgentShell`, `daemon.restart`,
  `daemon.showLogs` are missing, and `package.json` contributes no
  `keybindings`. M4 claims one command (`:402-403`). The largest gap in the
  document.
- Configuration (`:494-505`): `openCrossTaskFiles`, `sidebar.defaultExpanded`,
  `sidebar.activityCardDensity`, `theme`, `notifications.inputRequired`,
  per-task overrides in workspace state; scopes are `machine-overridable`
  where the table says `window` / `machine`.
- Sidebar (`:93-130`): `Ctrl/Cmd+Shift+T`, settings cog, count dropdown,
  filter popover, drag-to-resize with Memento, virtualized list, status
  glyphs, badges (only "feedback"), Open in WebUI and Stop/pause row actions,
  `ran`-card output panel, read/edited cards at their line or range, replies
  to a running task without pending feedback (`reply-input-vm.ts:166-174`
  disables them), the ASR prompt from `visibleRanges` and the voice read-back
  sent only on OK (the code auto-sends, `webview/index.tsx:1409`; amended
  2026-11-21, [status:proposed]).
- Task Entry (`:134-158`): Repository, Base branch, multi-agent, Runtime,
  Delivery, Save Draft fields; the "open in this window" toggle.
- Shared code (`:190-197`): contexts still in `webui/app/src/contexts/`;
  Memento-backed Storage and Clock; shared deps add `shiki`, `tom-select`.
- Build (`:214`): dev HMR wiring.
- Agent HQ (`:228-247`): `newSessionMenuActions`; `supportsInterruptions` is
  `false` (`chat-sessions.ts:574`); Model A/B/D context-menu commands.
- BranchFS (`:316-338`): event-driven watch (the code polls every second,
  `agentharborfs.ts:22,1019`); conflict UI; editor-level refresh
  (`agentHarbor.onSwitchModified`, sandbox-diff consumption, LSP
  notifications), whose milestone M37 is superseded.
- Models (`:374-454`): "Open real branch path" only when mappable (offered
  unconditionally); "Edit branch" action; protocol fallback when an import
  has no mount (throws, `uri-handler.ts:412-415`); Model D home placeholder
  at index 0, `task-<id> · <title>` folder names, removal on dismiss; the
  `findInFolder` toggle (a `findInFiles` command instead); `"switch"`
  cross-task behaviour.
- Reliability (`:541-544`): bundle budget not enforced; no "Reconnecting…"
  banner; restart policy differs (auto-start retried every 60 s without
  limit or toast, `extension.ts:54,178-206`). Cold start is open in the
  plan (M47 `[-]`, `:2713`).
- Telemetry forwarding to the daemon (`:548`).
- Testing (`:554-769`): no `src/viewmodel/`, no `SidebarSurfaceVM`,
  `BranchFsWorkspaceVM`, `UriRouteVM` (M31 `:1528` names `UriRouteVM`; the
  behaviour lives in `uri-handler.ts` without a Vitest), no 90 % coverage
  gate, no `just ide-test-shared`; no WDIO page-object library,
  `scenarioTest` helper, failure diagnostics, `__snapshots__`, or
  `just ide-test-vscode-*` CI targets (the WDIO specs never run in CI;
  `ci.yml:1442-1443` runs Vitest, `:1802` the bench); smoke specs use the
  real daemon, not `webui/mock-server`; `AH_VSCODE_E2E_BINARY` instead of
  `VSCODE_INSIDERS_PATH`; the TS harness spawns `llm-api-proxy` directly
  rather than wrapping the Rust harness; Layer 3 missing.
- Packaging (`:773-780`): the release pipeline attaches no `.vsix`
  (`just ide-build-vscode-vsix` builds `dist/agent-harbor-vscode.vsix`);
  `ah editor uninstall` / `ah editor doctor` missing (`crates/ah-cli/src/editor.rs:48-53`);
  `ah editor install vscode` defaults to the Marketplace, where nothing is
  published while M42 is blocked; VSCodium / Cursor / Windsurf untested.

## Status-line corrections

- `specs/Editor-Support/Editor-Support.md:3` front matter `status: proposed`
  and the Documents table (`:17-19`, all "proposed"): the three extensions
  ship (plan M4-M33, M39-M41, M44, M45, M49-M56 completed).
- `specs/Editor-Support/Editor-Support.md:36-41,44` `[status:proposed]`
  sidebar, accordion, counter/picker, timeline, workspace coupling, task
  entry, feedback: shipped (M5-M7, M10-M12, M14-M16 completed).
- `specs/Editor-Support/Editor-Support.md:151` Layer 2 `[status:proposed]`:
  shipped (`tests/ide-e2e/`, M1, M2, M17 completed).

- `specs/Editor-Support/VS-Code-Extension-PRD.md:3` front matter
  `status: proposed`, `last_updated: 2026-05-18`, although the body carries
  2026-11-14 and 2026-11-21 amendments and `[status:implemented]` items.
- VS Code PRD `[status:proposed]` sections that ship under completed
  milestones: Key Use Cases 1-7 (M5-M8, M21, M24), Focused-task header (M5),
  Activity timeline and Reply input (in part; M5, M7, M27), Task Entry Flow
  (in part; M6), Shared code (M0), Webview boundary (M5), Build & bundling
  (M4), Surface choice (M26), Daemon discovery (M4), BranchFS provider (M49,
  M50), Cross-task file open default (M22), "Why a custom SCM provider"
  (`:481`, M21), Webview crash recovery (`:544`, M5), Layer 2 WDIO (`:565`,
  M4-M27), the no-own-telemetry half of `:548`, and `ah editor install
  vscode` (`:775`, M42 `[X]` `:2274`).
- VS Code PRD `:304-306` "the current implementation registers
  `agentharborfs` with `isReadonly: true` and throws NoPermissions" is false
  at the tip: the provider is registered without `isReadonly` and writes
  work (`ide-plugins/vscode/src/agentharborfs.ts:275-277,599-708`; M50).
- VS Code PRD `:326-338` Editor-level refresh correctly stays proposed (its
  milestone M37 is superseded).

## Unspecified behaviour noticed

- VS Code registers about 15 hidden `agentHarbor.test.*` commands in
  production builds (`ide-plugins/vscode/src/extension.ts:303-309`,
  `scm.ts:375-386`); `agentHarbor.test.windowBroker.focusOrOpen` opens an
  arbitrary folder in a new window for any caller. Other extensions already
  run with the same privileges, so this is not a boundary, but no spec
  states it.
- VS Code `agentHarbor.newTask.llmProviderApiKey` is a plain setting
  (`package.json:151-287` holds ten `newTask.*` keys the PRD does not list),
  which Settings Sync can carry; no spec says where the key lives.
- VS Code settings and commands the PRD does not list: `documentationUrl`,
  `ahPath`, `pidFilePath`, `probeIntervalMs`; `daemon.showDiagnostics`,
  `openDocumentation`, `uri.open`, `uri.handleExternal`,
  `openTerminalInFocused` (named in Model D only), `scopeSearchToFocused`,
  `scm.checkpoint`. `Agent Harbor: Open URI` from the palette has no input
  box and fails on `undefined` (`uri-handler.ts:297-299,319-320`), although
  the docs site tells users to run it and enter the URL
  (`apps/docs.agent-harbor.com/app/editor-support/sharing/page.mdx:37-38`).
- The VS Code webview polls `listSessions` every 500 ms on top of SSE
  (`webview/index.tsx:1006`); the window broker re-registers every second.
- The VS Code URI handler accepts only loopback hosts for explicit
  `http(s)` import hosts (`uri-handler.ts:126-154`).
- The webview Resume button is disabled while its own request is in flight
  (`task-status.tsx:69`), a narrower guard than the spec's; recorded in the
  VS Code resume issue.

## Questions for the owner

1. Is a `[status:proposed]` section whose deliverable a completed milestone
   claims binding? This audit filed only such gaps and `[status:implemented]`
   ones, and listed the rest above.
2. Which name is canonical for the open-in-new-instance command in Emacs and
   VS Code (see the contradiction issue)?

## Extra gaps over the caps

None so far.

## Out-of-scope candidates

None so far.
