# Interactive Login Requests — Campaign Log

Worktree: `/home/zahary/ah/login-campaign-wt`
Branch: `login-requests-campaign`
Base: `agent-harbor-product/main` @ `e918a0d6d` (spec + milestones present)
Isolation: single outer git worktree; agentic loop runs `--working-copy in-place --no-sandbox` inside it.

## Phase 0 — Setup
- [x] Worktree created off `agent-harbor-product/main` (`git worktree add --detach`).
- [x] `platform` submodule initialized (`2aac1a794`).
- [ ] Build `ah` (in progress).

## Isolation finding (code review)
- `run_agentic` runs the supervisor in-place on `repo_root.canonicalize()` (implement.rs:382); no worktree created by the agentic outer loop itself.
- Supervisor spawns inner `ah implement <file> <milestone>` with default `--working-copy in-place` (default at implement.rs:151-157; driver workflow forbids worktrees/sandbox, ah-lib/workflows/subagent-milestone-execution.md:104-105).
- `prepare_writable_workspace(InPlace)` returns the repo path directly (git.rs:848-856) — no per-session worktree. `Worktree` mode (git.rs:857+) is the only arm that generates per-session worktrees, and it is not used.
- Conclusion: agentic + in-place inside a pre-created worktree => single-shared-worktree model. Verified empirically below.

## Phase 1 — Session listing / by-campaign gap
- Each inner `ah implement <milestone>` runs the loop-driver one-off strategy -> `createTask` (POST /tasks) — one task per milestone invocation. A campaign therefore spans MULTIPLE tasks.
- No campaign entity/id exists (Glossary: campaign is not persisted). Sessions are unified by sharing ONE campaign REST server (implement.rs:431-461).
- Working hypothesis: `ah session list` against the shared campaign server (`AH_REMOTE_SERVER`) enumerates ALL campaign sessions across milestone tasks. To be verified empirically.

## Phase 1 — VERIFIED (live, against campaign server http://127.0.0.1:43107)
- `ah task sessions <task_id>` -> returns the milestone's session. WORKS.
- `ah session list --task <task_id>` -> returns the session. WORKS.
- `ah session list` (no `--task`) against the campaign server -> ALL campaign sessions. WORKS.
- By-campaign answer: a campaign does NOT map to one task. Each `ah implement <milestone>`
  creates its own loop -> its own task (POST /tasks, one-off/PLANNING strategy). The campaign
  spans MULTIPLE tasks, unified ONLY by the shared campaign REST server. Therefore the
  "enumerate all campaign sessions" need is already met by `ah session list --remote-server
  <campaign-url>` (DRY, no new surface required). The campaign server URL is printed at launch
  ("Agentic campaign REST server: <url>") and exported as AH_REMOTE_SERVER to the supervisor +
  every inner `ah implement`. Minor ergonomic gap: discovering that URL as an outside observer
  (it is only on stdout). No `--campaign` filter exists in FilterQuery and none is needed.

## Phase 2 — Campaign run (M0–M6)
- Launched: `ah implement <milestones> --loop agentic --working-copy in-place --no-sandbox --agent claude`
- Supervisor: `claude --print --model sonnet` reading the agentic driver prompt.
- Campaign REST server: http://127.0.0.1:43107 (my worktree's ah-rest-server).
- M0 implementer session 3839aef8-... Running; creating LoginRequest migrations + handlers + types.

## Phase 3 — Observability verification (live)
- `ah session files <id>` -> real changed-files list (LoginRequest migrations, handlers/login_request.rs,
  types.rs, ...). Reflects in-place worktree edits. CORRECT.
- `ah session diff <id>` -> real patch content. CORRECT.
- session.workspace = { snapshotProvider: in_place, mountPath: /home/zahary/ah/login-campaign-wt }.
  NO /tmp/workspace placeholder. Bound to the single shared worktree.
- Isolation invariant: `git worktree list` count stable at 4 (my worktree + 3 pre-existing
  unrelated); no per-milestone worktrees spawned.

## Phase 4 — DRY threads/export refactor
- NOTE: on this base, `crates/ah-rest-server/src/conversation_export.rs` is SESSION-EVENT export
  (render_markdown/render_html of a Session's events) — unrelated to provider-chat export. The
  Phase-4 primitives live on the Electron side.
- Base already has (electron-app/.../adapters): `exportChat`/`ExportedChat`/`ExportFormat`
  (base-adapter.ts:287,799; chatgpt/index.ts:1887), `conversationUrl` (base-adapter.ts:871),
  `openMostRecentConversation` (base-adapter.ts:889). These are the existing full-history-export +
  navigation primitives.
- Uncommitted `ah threads` diff (primary tree) adds NEW: `listThreads`/`openConversation`/
  `extractConversationMarkdown` (adapters) + `list_threads`/`get_thread` (cloud_coding.rs) +
  threads.rs CLI + display_session.rs additions.
- DRY plan: port the threads stack onto the base; build the new `openConversation` on
  `conversationUrl`/`openMostRecentConversation`, and `extractConversationMarkdown` on the same
  DOM-extraction primitive `exportChat` uses (share, don't duplicate). Add tests.
- Sequencing: Phase 4 edits happen AFTER M0-M6 (one-editor-at-a-time rule; the campaign is
  actively editing the worktree).
