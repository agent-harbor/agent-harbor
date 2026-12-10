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
| `specs/Editor-Support/Emacs-Extension-PRD.md` | 736 | in full | ~188 | 80 | 61 | 41 | 10 | 4 | 3 (+1 shared) |
| `specs/Editor-Support/VS-Code-Extension-PRD.md` | 830 | in full | ~194 | 87 | 48 | 54 | 9 | 5 | 6 |
| `specs/Editor-Support/Vim-Extension-PRD.md` | 790 | in full | ~155 | 80 | 48 | 21 | 7 | 3 | 1 (+1 shared) |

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

### specs/Editor-Support/Emacs-Extension-PRD.md (read in full, lines 1-736)

Audited by an Opus sub-agent at high effort; the coordinator re-checked
every filed finding. About 190 statements: IMPLEMENTED ~80, DIFFERS ~61,
MISSING ~41, CONTRADICTS 4, plan-open 2, UNSPECIFIED 10 (below). The
`[status:implemented]` items (`:107` resume, `:174-230` task-prompt mode,
`:644-704` packaging and versioning) are all IMPLEMENTED. Code read:
`ide-plugins/emacs/*.el` (all but parts of `agent-harbor-rest.el` and
`agent-harbor-branchfs.el`, which were checked by symbol), its ERT tests,
`tests/ide-e2e/emacs/`, the Doom and Spacemacs wrappers,
`crates/ah-cli/src/editor_mux.rs`, `editor.rs`, `autocomplete.rs`, and the
packaging scripts.

Filed (re-verified at `e6e2e741a2`):

| Spec | Statement | Class | Code | Claimed by | Issue |
| --- | --- | --- | --- | --- | --- |
| `:136` | one reply overlay at the bottom while input is pending | DIFFERS | `agent-harbor-sidebar.el:1363-1364` (`erase-buffer` + mode re-entry), `agent-harbor-reply.el:34,208-224` (`agent-harbor-reply--overlay` reset, overlay leaked) | M11 `:724` | `issues/2026-12-10-the-emacs-sidebar-leaks-a-reply-overlay-on-every-render-so-feedback-prompts-pile-up-and-outlive-the-answer.org` |
| `:103`, `:48` | RET on a task row focuses that task and re-roots | DIFFERS | `agent-harbor-sidebar.el:1503-1533` (`agent-harbor-sidebar-select-task` prompts with the first task as default) | M10, M12 | `issues/2026-12-10-ret-on-an-emacs-sidebar-task-row-ignores-the-row-and-a-bare-ret-focuses-the-first-task.org` |
| `:104` | under a multiplexer, a new pane with `emacsclient -t`, current frame untouched | DIFFERS | `agent-harbor-mux.el:35-38` default args `("-n" ".")` | M18 `:989-991` | `issues/2026-12-10-emacs-open-in-new-instance-under-a-terminal-multiplexer-runs-emacsclient-n-which-opens-no-new-instance.org` |
| `:436` | `agent-harbor-voice-mode` default `'disabled` | DIFFERS | `agent-harbor-voice.el:23` `'click-to-talk` | M27 | `issues/2026-12-10-all-three-editor-plugins-default-voice-input-to-click-to-talk-where-their-prds-say-disabled.org` (cross-editor) |

Not filed, claimed by a completed milestone but over the cap (see "Extra
gaps over the caps"):

| Spec | Statement | Class | Code | Claimed by |
| --- | --- | --- | --- | --- |
| `:131` | `f` toggles auto-follow | DIFFERS | `agent-harbor-timeline.el:20-21,309-314`: the buffer-local flag is reset by the mode re-entry on every render (`agent-harbor-sidebar.el:1364`), and `goto-char point-was` (`:1432`) overrides the follow anyway; same cause as the overlay issue | M10 `:673-675` |
| `:294` | SSE cleanup tied to the side window's buffer-kill hooks | DIFFERS | only the curl process buffers have a `kill-buffer-hook` (`agent-harbor-sse.el:122-123`); `agent-harbor-sidebar-stop-refresh` (`agent-harbor-sidebar.el:1459-1466`) is called only from tests, so killing `*Agent Harbor*` leaves the 0.5 s poll and SSE running | M9 `:613-614` (borderline: may mean the curl buffer) |
| `:343`, `:346`, `:352-353` | per-buffer prompt with Cancel; `kill` reverts after saving; `added` refreshes Dired; `deleted` honours `keep-orphan-buffers` | DIFFERS / MISSING | `agent-harbor-workspace.el:180-201` (one choice for all buffers), `:246-250` (`kill` discards edits, as its docstring `:28-30` says), `:282-292` | M12 `:763-765` |
| `:399` | selecting a Magit Agent Harbor entry opens Ediff | DIFFERS | `agent-harbor-scm.el:484-485` (no section keymap; Ediff only via `d` in the fallback buffer, `:129,398-408`) | M19 `:1030` |
| `:119`, `:122` | timeline cards are magit-sections, compact by default | DIFFERS | `agent-harbor-timeline.el:265-270` (both branches use the fallback renderer; cards expanded unless collapsed) | M10 `:673-675` |
| `:300` | header line `AH ●` / `AH ◐` / `AH ✗` | DIFFERS | `ide-plugins/emacs/agent-harbor.el:66-74` uses ● for all three | M9 `:595` |
| `:298`, `:427` | `agent-harbor-auto-start-daemon` default `t`, `ah webui --background`, 250 ms / 10 s poll | DIFFERS (spec stale; plan note `:616-619` names the shipped variable) | `agent-harbor-daemon.el:47-61` (`agent-harbor-daemon-auto-start` nil, `ah daemon serve --daemon-child …`); `crates/ah-cli/src/webui.rs:39-59` has no `--background` | M9 `:615` |
| `:416` vs `:50`, `:411` | `[[agent-harbor:task/<id>]]` vs `[[ah:task/<id>]]` | CONTRADICTS (internal) | `agent-harbor-uri.el:294-296` registers `ah` only | M24 |
| `:416` | OS `emacsclient` handler registration "is documented in Handling-AH-URL-Scheme.md" | CONTRADICTS | `specs/Handling-AH-URL-Scheme.md:740-748` allows only `ide=vscode\|cursor\|windsurf\|ask` and never mentions Emacs | not claimed |
| `:320` vs `:333` | sandboxed mode "Linux/Windows only" vs "no longer a product mode" | CONTRADICTS (internal) | `agent-harbor.el:63-64` still appends " sandboxed" | M52 retired it |
| `:487` vs `:636` | Layer 2 runs the real daemon; Layer 3 swaps in "the mock daemon fixture" | CONTRADICTS (internal) | — | not claimed |

Ledger only, proposed and not claimed by a completed milestone (MISSING
unless noted):

- Keybindings (`:446-455`): `C-c h o/t/r/s/w/d` unbound;
  `agent-harbor-new-task` (shipped as `agent-harbor-task-entry-open`),
  `-switch-task`, `-reply`, `-open-agent-shell`, `-open-in-webui` absent
  (`ide-plugins/emacs/agent-harbor.el:52-58`); `agent-harbor-daemon-status`
  exists but is unbound; `/` and `g r` absent.
- Configuration (`:422-438`): `sidebar-side`, `keep-orphan-buffers`,
  `activity-card-density`, an `auto-follow` defcustom, `new-instance-target`,
  `voice-record-program`, `notifications`; `sidebar-width` is 82 columns,
  not 0.30; the daemon and REST groups sit under `tools`, not
  `agent-harbor`.
- Sidebar and timeline UI (`:58-132`): magit-section accordion, glyphs,
  badges, tooltip, faint rule, the stream picker as a clickable widget,
  `[Open WebUI] [Open Diff Browser] [Open Agent Shell]`, `g r`, `D`, `o` (the
  key is `O`), `M-RET` / `mouse-2`, `j`, `M-n`/`M-p`, `/` search, Ediff from
  `edited` cards, the `ran` output buffer, the `*Agent Harbor Logs*` click;
  `agent-harbor-stash-on-switch` (`:48`) does not exist.
- Reply (`:136-138`): `C-c C-c` / `C-c C-k` in the overlay and `M-RET` for
  the popup (shipped as `C-c C-r`, `C-c C-m`); `agent-harbor-voice-toggle`;
  the voice read-back sent only on OK (amended 2026-11-21; voice replies
  submit at once, `agent-harbor-voice.el:138-151`).
- Task entry (`:142-165`): buffer name `*Agent Harbor: New Task*` (shipped
  without the colon), bottom side window 0.40, Repository / Base branch /
  Agents / Runtime / Delivery / "open in frame" fields, `+`/`-`, Save Draft
  (`POST /drafts`); repository default from git toplevel, not
  `project-root`; no re-root after submit. M11 claims only the field buffer.
- Re-root (`:324-364`): project.el forget/remember, Dired refresh, re-adding
  watches and pausing auto-revert, killing compilation/grep/xref buffers,
  eglot/lsp restart, the virtual-root fallback, `vc-dir` refresh, the
  `transient` buffer group, stashing to `~/.cache/agent-harbor/emacs-stash/`
  (the daemon `/stash` route is used), and per-frame re-root (state is
  global, `agent-harbor-workspace.el:42-44,325-334,405`, so "Multiple frames
  at different tasks are supported", `:363`, cannot hold); `C-c h s`.
- BranchFS (`:327-380`): the TRAMP-style `/agent-harbor:<bid>:/…` name;
  `file-notify-add-watch` from daemon events ("when available"); process
  operations on virtual names fall through to `temporary-file-directory`
  (`agent-harbor-branchfs.el:302-309`).
- URI (`:406-418`): `:follow agent-harbor-uri-follow` and `:export` (the
  code uses another function and has no exporter); the deferred
  "Fetching… / Branch ready" import (synchronous `message`).
- Testing (`:476-640`): Layer 1 Vitest view models, `emacs_host.rs` PTY host
  (batch Emacs is used), `fixtures/init`, insta snapshots,
  `just ide-test-emacs-*`, the Emacs 29/30 matrix, Layer 3,
  `test/manual-checklist.org`.
- Dependencies (`:468`): `Package-Requires` lists neither plz nor
  magit-section (`ide-plugins/emacs/agent-harbor.el:7`).
- Plan lists as not done (not gaps): the virtual cross-task preview and the
  URI BranchFS fallback (M23 `[ ]`, `:1172-1175`); MELPA / Doom / Spacemacs
  upstream publication (M43 `[ ]`, `:2361,2364,2366`); cold-start and stress
  budgets (M47 `[-]`, `:2712-2718`).

### specs/Editor-Support/Vim-Extension-PRD.md (read in full, lines 1-790)

Audited by an Opus sub-agent at high effort; the coordinator re-checked the
filed finding and the over-cap installer finding. About 155 statements:
IMPLEMENTED ~80, DIFFERS ~48, MISSING ~21, CONTRADICTS 3, plan-open or not
verified 3, UNSPECIFIED 7 (below). Of the `[status:implemented]` items,
resume (`:107`), task-prompt mode (`:172-233`), the mirror, Nix and vimdoc
packaging (`:643-663`), the install flags and refusals (`:664-668`,
`:700-702`), version coupling (`:683-691`, `:695-696`) are IMPLEMENTED;
`:664-671` (the bundled installer), `:692-694` (daemon "starts on demand")
and `:652-654` (rocks.nvim) are not (below). Code read: everything under
`ide-plugins/nvim/` (`panel.lua`, `workspace.lua`, `reply.lua`,
`task-entry.lua`, `branchfs.lua`, `scm.lua`, `rest.lua`, `sse.lua` and the
Vim 9 `autoload/agent_harbor.vim` in part, by symbol), `crates/ah-cli/src/editor.rs`,
`open.rs`, `editor_mux.rs`, `scripts/ide-publish-editor-mirrors.cjs`,
`nix/editor-plugins.nix`, `.github/workflows/editor-plugin-mirrors.yml`,
`ide-plugins/mirrors/nvim/rockspec.in`, and
`tests/ide-e2e/vim/tests/scenario_branch_switch.rs`. Most other e2e test
bodies were checked by name only.

Filed (re-verified at `e6e2e741a2`):

| Spec | Statement | Class | Code | Claimed by | Issue |
| --- | --- | --- | --- | --- | --- |
| `:359` | `'stash'`: stash each modified buffer, "then revert" | DIFFERS | `ide-plugins/nvim/lua/agent-harbor/workspace.lua:376-380` (`handle_modified_buffers` clears `modified` without reloading), `:439-453` (`apply_manifest_to_buffers` only renames a path missing from the manifest) | M16 `:903,913` | `issues/2026-12-10-the-neovim-stash-switch-policy-carries-stashed-edits-into-the-next-branch-marked-clean-instead-of-reverting-them.org` |
| `:463` | `voice_input.mode` default `'disabled'` | DIFFERS | `ide-plugins/nvim/lua/agent-harbor/config.lua:59` `click-to-talk` | M27 | `issues/2026-12-10-all-three-editor-plugins-default-voice-input-to-click-to-talk-where-their-prds-say-disabled.org` (cross-editor) |

Not filed, in a `[status:implemented]` section or claimed by a completed
milestone, but over the cap (see "Extra gaps over the caps"). The first is
the strongest unfiled finding of this audit:

| Spec | Statement | Class | Code | Claimed by |
| --- | --- | --- | --- | --- |
| `:664-671`, `:700-705` | "Bundled with `ah`": a bare `ah editor install vim` installs the plugin into `stdpath('data')/site/pack/…` `[status:implemented]` | DIFFERS | `crates/ah-cli/src/editor.rs:534-540` (`build_vim_install_plan`) defaults to `default_vim_source_dir()` (`:944-946`) = `workspace_root_from_cli_crate()` (`:1006-1012`), the compile-time `CARGO_MANIFEST_DIR`, and bails when it is absent; any `ah` not run from its own build checkout (Nix, tarball, Homebrew) fails. `default_vim_pack_install_dir` (`:962-973`) hard-codes `~/.local/share/nvim`, wrong on Windows (`%LOCALAPPDATA%\nvim-data`) and under `NVIM_APPNAME`. Tests always pass `--plugin-dir` (`crates/ah-cli/tests/editor_integration.rs:418,487,547,577,604`). Severity medium. | M44 `:2442` |
| `:692-694` | `:checkhealth`: a disconnected daemon is a warning because "the plugin starts it on demand" `[status:implemented]` | DIFFERS | `config.lua:12` `auto_start = false`; `daemon.lua:178-186` starts it only when `auto_start`; `health.lua:164-173` itself says "set daemon.auto_start = true"; vimdoc `doc/agent-harbor.txt:269-270` repeats the claim | the section marker |
| `:652-654`, `:744-748` | `rocks.nvim` installs from the mirror with `:Rocks install agent-harbor.nvim` `[status:implemented]` | DIFFERS (medium confidence) | `ide-plugins/mirrors/nvim/rockspec.in:3-5` and `ide-plugins/mirrors/README.md:105-107`: the rock is deliberately not uploaded to luarocks; `:Rocks install <name>` resolves names from luarocks manifests, so a by-name install from a git mirror needs `rocks-git.nvim` and `owner/repo` syntax | M44 |
| `:391-394` | "a small Agent Harbor explorer buffer" with netrw-like list/open/mkdir/rm/mv/cp | DIFFERS | `ide-plugins/nvim/lua/agent-harbor/branchfs.lua:320-378` (`:AgentHarborBranchFs{List,Mkdir,Delete,Rename,Copy}` commands; `List` prints); `:edit` of a directory URI errors (`:131-173`); Vim 9 parses only `branch/<id>/<path>` (`autoload/agent_harbor.vim:163-171`) | M51 `:3057` |
| `:263`, `:266`, `:529` vs `:644` | plugin root `ide-plugins/vim/` vs `ide-plugins/nvim/` | CONTRADICTS (internal; `specs/Repository-Layout.md:591` and the tree say `nvim`) | — | — |
| `:509` vs `:28`, `:620` | Vim 9 task entry "falls back to a plain split" vs "omits task entry" | CONTRADICTS (internal) | the code prints an unsupported message (`autoload/agent_harbor.vim:1719-1721`) | M41 |
| `:484` vs `:431` | `:AgentHarborGoto` "also handles `ah://...` URLs" vs the `agent-harbor://` scheme | CONTRADICTS (`specs/Handling-AH-URL-Scheme.md:3`) | `ide-plugins/nvim/lua/agent-harbor/uri.lua:50-54` rejects `ah://` | M24 |

Ledger only, proposed and not claimed by a completed milestone (MISSING
unless noted):

- Keymaps and commands (`:47-51`, `:476-492`): no default `<leader>a*`
  keymaps and no `keymaps` config; `:AgentHarborSwitch`, `:AgentHarborShell`,
  `:AgentHarborWebUI` and `:AgentHarborDaemon restart|logs` absent;
  `:AgentHarborGoto` takes only a URL in Neovim (`uri.lua:50-54`, and errors
  for a task with no local branch, `:272-274`) and only a task id in Vim 9
  (`plugin/agent_harbor.vim:11`); `:AgentHarborOpenNew` has no picker
  (`mux.lua:84-116,205-224`); `:AgentHarborReply` uses `vim.fn.input`
  (`init.lua:88-94`).
- Panel (`:55-132`): `panel.mode` and 82 columns instead of `panel.style`
  and 40; no decoration provider; keys `<Tab> n/p o g? gn gw gd gs / <C-]>`,
  `]c [c ]C [C gG gf` absent (`ftplugin/agent-harbor.lua:16-38` binds
  `<CR> n a r R s C za zo zc q`); folds are re-rendered `[+]`/`[-]` rows, not
  native folds; tasks take 2-4 lines in daemon order; the `Stream:` line is
  a `Session:` line; no WebUI / Diff / Shell action row; no foldable cards
  or `card_max_lines`; edited cards open a preview float, ran cards do
  nothing; no auto-follow; the timeline vocabulary differs from the WebUI's
  (`timeline.lua:128-146,282-298`).
- Reply and voice (`:136-138`): the overlay is display-only and not
  focusable (`reply.lua:160-208`); the multi-line split is
  `:AgentHarborReply!` with `<C-c><C-c>` and `buftype=nofile`, so the spec's
  `:w` would fail; no voice read-back.
- Task entry (`:142-163`): float only, no `taskEntry.style`, no filetype,
  different fields and keys, no `+`/`-`, no save-draft.
- Re-root (`:356-377`): the prompt is one s/k/d/a choice with no buffer
  list (`workspace.lua:285-339`); `kill` runs `bdelete!` instead of
  `:edit!`; the key is `workspace.on_switch_modified`, so the spec's
  top-level `on_switch_modified` is ignored; stashes go to the daemon, not
  `stdpath('cache')`; no `cwd_scope` (always `tcd`), no BranchFS virtual root
  when the daemon gives no mount path (`workspace.lua:619-625` errors), no
  `keep_orphan_buffers`, no refresh of listings for `added`, no quickfix
  clearing; LSP notifications go to every client and there is no
  `LspRestart` allow-list (`workspace.lua:539-565`).
- BranchFS (`:385-391`): no `diff` URIs, no BufEnter/BufDelete handlers,
  Vim 9 handles branch URIs only.
- Cross-task open and SCM (`:405`, `:419`): banner wording differs
  (`panel.lua:882-884`); the changes buffer is named "Agent Harbor
  Changes", and there is no `gd`.
- URI (`:431-433`): `ah open vim` has no `--listen` fallback
  (`crates/ah-cli/src/open.rs:324-365`); no BranchFS fallback when an import
  has no mount path; the "Fetching branch…" state is only a `g:` variable.
- Daemon and status (`:308-310`, `:499`): auto-launch runs `ah daemon
  serve …` with `auto_start` off by default (not `ah webui --background`);
  the statusline shows `○` and a word, not `✗`; SSE backoff is 250 ms to
  5 s, not 1 s to 30 s (`sse.lua:197-198`).
- Configuration table (`:439-476`): besides the above, no
  `new_instance_target` (`mux.open_new_mode` stands in), `card_density`,
  `auto_follow`, `notifications`.
- Vim 9 (`:505-512`): window matches instead of text properties, no git
  refresh on re-root (gitsigns is Neovim-only anyway, so `:507`'s ✅ is
  questionable), polling instead of `job_start` SSE, and the `stash` choice
  is a no-op (`autoload/agent_harbor.vim:1502-1512`; M41's verification
  checks only the selected action).
- Testing (`:529-639`): no Layer 1 view models or codegen, Layer 2 uses
  headless Neovim and JSON rather than a tui-testing PTY, no
  `neovim_host.rs` or `fixtures/init`, no `test.timeline_state()`, no
  `just ide-test-vim-*` recipes or CI matrix, no `tests/manual.md`.
- Plan lists as not done (not gaps): the virtual cross-task preview (M23
  `[ ]`, `:1174-1181`); performance budgets (M47 `partially_completed`);
  Layer 3 nightly (not verified).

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

- `specs/Editor-Support/Emacs-Extension-PRD.md:3` front matter `status:
  proposed`: the package ships (M9-M12, M18, M19, M24, M27, M31, M51, M55
  completed).
- Emacs PRD `[status:proposed]` sections that ship under completed
  milestones: Goals `:17`, `:21`; Key Use Cases `:46-50`; the side window,
  header, Active Tasks accordion, focused-task header and activity timeline
  (M10, `[X]` `:672-676`); Reply input (M11, `:724`); Task Entry Flow (M11,
  `:722-723`); module layout, REST, SSE and daemon discovery (M9,
  `:607-615`); "The Emacs advantage" and the BranchFS file-name handler (M51,
  `:3056-3058`); "What re-root the frame means" (M12, `:762-767`); Magit / vc
  (M19, `:1028-1030`); URI handling (M24, M31, M55); Doom / Spacemacs
  artifacts `:466` (M43 `[X]` `:2363,2365`); `ah editor install emacs` `:675`
  (M43 `[X]` `:2367-2369`). Cross-task file open (`:389-393`) ships for local
  branches only (M23 `[X]` `:1167,1176-1179`; the virtual preview is `[ ]`),
  so its marker should be split.

- `specs/Editor-Support/Vim-Extension-PRD.md:3` front matter `status:
  proposed`: the plugin ships (M13-M16, M20, M24, M27, M31, M41, M44, M51,
  M52, M55 completed).
- Vim PRD `[status:proposed]` sections that ship under completed
  milestones: Goals `:17`, `:19-21` (M13, M16, M44); Buffer model `:81`
  (M14); Active Tasks accordion `:98`, whose `:107` bullet is already
  `[status:implemented]` (M14); Reply input `:134` (M15, M27); Task Entry
  Flow `:140` (M15); REST and SSE `:301` and Daemon discovery `:306` (M13);
  "The Neovim advantage" `:314` and BranchFS protocol handlers `:383` (M51,
  M52); "What re-root means" `:352` (M16); Git plugin integration `:411`
  (M20); URI handling `:429` (M24, M31, M55); Vim 9 compatibility `:514`
  (M41); Layer 2 `:538` (M1, M14, M46); the Vim 9 packaging line `:673`
  (the mirror ships `autoload/`). Cross-task file open `:401` ships for
  local branches only (M23 `[X]`; the virtual preview is `[ ]`), so its
  marker should be split, as in the Emacs PRD.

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

- Emacs retries every POST on any error, `POST /api/v1/tasks` included
  (`ide-plugins/emacs/agent-harbor-rest.el:205-218,725-730`): a timeout after
  the daemon accepted the request can create a duplicate task. No spec says
  whether task creation is retried; worth an owner look.
- Emacs: the whole "Actions: [Share Task] [Reply] [New Task]" span carries
  `agent-harbor-action share-task` (`agent-harbor-sidebar.el:1266-1271`), so
  RET or a click on [Reply] or [New Task] creates a share URL; the
  feedback banner's `[Approve] [Reject]` text is not clickable (RET falls
  through to the task prompt, `:1298-1304`). No spec states these, but the
  labels promise other actions.
- Emacs: each 0.5 s sidebar refresh runs a synchronous daemon probe (up to
  three health URLs plus capabilities, `agent-harbor-sidebar.el:1050`,
  `agent-harbor-daemon.el:129-149`) on top of the 1 s monitor (relevant to
  `:460`, idle CPU); the SSE backoff never resets after a successful
  reconnect (`agent-harbor-sse.el:89-96`); the BranchFS handler makes
  `set-file-modes` a silent no-op (`agent-harbor-branchfs.el:540-541`); the
  Spacemacs `agent-harbor-enable-daemon-auto-start` variable is never read
  (`ide-plugins/emacs/spacemacs/layers/agent-harbor/config.el:6`);
  `C-c C-k` in task-prompt mode asks `yes-or-no-p` first.

- Neovim: the re-root prompt float is opened with `enter=true` and is not
  closed after the choice (`ide-plugins/nvim/lua/agent-harbor/workspace.lua:304`;
  `close_prompt` runs only before the next prompt), so the cursor stays in
  it and `restore_stash`'s `:edit` runs inside the float; the M16 test
  asserts `promptVisible == true` after the switch.
- Neovim: the "Actions: [Share Task] [Reply] [New Task]" panel line carries
  one `share_action` (`panel.lua:1509,1934`), so `<CR>` on [Reply] or [New
  Task] shares the task (the same pattern as Emacs).
- Vim 9: `:AgentHarborDaemon` calls `agent_harbor#setup({})`, which resets
  the user's configuration (`plugin/agent_harbor.vim:17`).
- Commands, keys and settings with no spec text: `:AgentHarborShareTask`,
  `:AgentHarborDocs`, `:AgentHarborVoiceReply`, `:AgentHarborBranchFs*`;
  panel keys `a r R s q`; `AH_DAEMON_URL`; the `sandboxed` statusline
  suffix; task-prompt `<leader>ac`; `ah editor install vim --dry-run`;
  `mux.open_new_mode`. The vimdoc names the `:AgentHarborOpenNew` argument
  `{workspace}` but the code takes a task id (`doc/agent-harbor.txt:142`,
  `init.lua:51`).

## Questions for the owner

1. Is a `[status:proposed]` section whose deliverable a completed milestone
   claims binding? This audit filed only such gaps and `[status:implemented]`
   ones, and listed the rest above.
2. Which name is canonical for the open-in-new-instance command in Emacs and
   VS Code (see the contradiction issue)?
3. Should `ah editor install vim` (and `ah editor install emacs`, which
   shares the pattern) fetch the published mirror or embed the plugin,
   rather than default to the build checkout's source path?
4. Should `daemon.auto_start` / `agent-harbor-daemon-auto-start` default to
   on, as the Vim (`:445`) and Emacs (`:427`) PRDs say, or should the PRDs
   and the `:checkhealth` text drop "starts it on demand"?
5. Is the `rocks.nvim` path meant to work by registry name (which needs a
   luarocks upload) or through `rocks-git.nvim`?
6. Is the BranchFS "explorer" (Vim `:391-394`, M51) meant to be a buffer or
   the shipped `:AgentHarborBranchFs*` commands?
7. Is a magit-section sidebar (Emacs `:58-132`) still the target, or is the
   shipped plain-text renderer the design?
8. Should the Emacs and Neovim `kill` switch policy discard edits (as
   shipped and documented in the docstring) or revert after saving?
9. Which Org link type is canonical, `ah:` or `agent-harbor:` (Emacs `:50`,
   `:411` vs `:416`)?
10. The VS Code defaults `Ctrl/Cmd+Shift+T` and `Ctrl/Cmd+Shift+N`
    collide with built-in VS Code bindings (reopen closed editor, new
    window); keep, or move?
11. `enabledApiProposals` in the VS Code manifest conflicts with the PRD's
    "no proprietary APIs" goal and blocks Open VSX/VSCodium use of those
    paths; which wins?
12. After FST-B-56 removed the shared WebUI components, should the PRDs stop
    naming `<ActivityTimeline>` / `<DraftTaskCard>` as the webview's
    components?
13. Should Emacs retry a timed-out `POST /api/v1/tasks` (it does today,
    which can create a duplicate task)?

## Extra gaps over the caps

The caps (12 issues, 3 waiting on an owner decision) were reached: 12 issues
filed, 2 of them owner decisions. These findings are in a
`[status:implemented]` section or claimed by a completed milestone and are
not filed; each is detailed in its document's "Not filed" table above. In
rough priority order:

1. Vim `:664-671`: a bare `ah editor install vim` uses the compile-time
   source path and a Linux-only pack directory (medium; the Emacs installer
   shares the source-path pattern, `editor.rs:940`).
2. Emacs `:131`: auto-follow is reset on every render (same root cause as
   the filed overlay issue).
3. Emacs `:294`: killing the sidebar leaves the 0.5 s poll and SSE running.
4. VS Code `:530-531`, `:537`: `?path=` is ignored and snapshot links
   replace the window instead of previewing.
5. Vim `:692-694`: `:checkhealth` says the daemon starts on demand; by
   default it does not.
6. Vim `:652-654`: `:Rocks install agent-harbor.nvim` cannot resolve a rock
   that is not on luarocks (medium confidence).
7. Emacs `:343`, `:346`, `:352-353`: one choice for all modified buffers,
   `kill` discards, no Dired refresh, no `keep-orphan-buffers`.
8. Vim `:391-394`: no explorer buffer.
9. Emacs `:399`: Magit entries do not open Ediff.
10. Emacs `:119`, `:122`: cards are not magit-sections.
11. VS Code `:536`: the "Fetching branch…" placeholder is a notification.
12. Cosmetic or stale-spec DIFFERS: Emacs `:300` glyphs, `:298`/`:427`
    auto-start; VS Code `:779` engine, `:205` CSP (stricter), `:400-401`,
    `:449`, `:469`.
13. CONTRADICTS kept in the ledger: VS Code `:11`/`:120`/`:155`/`:197`
    (shared components), `:39`/`:56`/`:175` (`ah://`), `:486` (terminal
    route); Emacs `:416` (Org link type and the OS handler), `:320` vs
    `:333`, `:487` vs `:636`; Vim `:263` (plugin root), `:509` (Vim 9 task
    entry), `:484` (`ah://`).

## Out-of-scope candidates

| Candidate | Evidence | Owning group or document |
| --- | --- | --- |
| No OS-level `agent-harbor://` → `vscode://` translation, and no OS handler registration for `ah open vim` / Emacs | `specs/Handling-AH-URL-Scheme.md:740-748` lists only `ide=vscode\|cursor\|windsurf\|ask` | ah-top (`specs/Handling-AH-URL-Scheme.md`) |
| `docs/Component-Architecture.md:526` names `agent-harbor-uri-handle-arg`, which does not exist | `rg` finds no definition | docs owners |
| The plan names WebdriverIO 9.x while the VS Code test package pins `^8.46` | `milestones/Editor-Support/Editor-Support.milestones.org` vs `ide-plugins/vscode/package.json` | Editor-Support plan owner |
| The docs site says to run `Agent Harbor: Open URI` and enter a URL; the command has no input box | `apps/docs.agent-harbor.com/app/editor-support/sharing/page.mdx:37-38`, `ide-plugins/vscode/src/uri-handler.ts:297-299,319-320` | docs owners |
| `ah editor install emacs` defaults to the same compile-time source path | `crates/ah-cli/src/editor.rs:940` (`default_emacs_source_dir`) | editor integrations (Emacs PRD packaging; same owner as Vim finding 1 above) |

## Not read

- Vim PRD: most `tests/ide-e2e/vim/tests/*.rs` bodies (checked by test name),
  `panel.lua` 1-185 and 653-1236 and most of `rest.lua` (checked with `rg`
  by symbol). Nothing in them was needed to classify a statement.
- Emacs PRD: parts of `agent-harbor-rest.el` and `agent-harbor-branchfs.el`
  (checked by symbol).
- The other areas named in the task title (FS-Snapshots,
  Nix-Devcontainer, REST-Service, VM-Orchestration, Formal, Schemas): not
  in this part's scope list.
