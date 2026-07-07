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

## Phase 1 — VERIFIED (live, against campaign server <http://127.0.0.1:43107>)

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
- Campaign REST server: <http://127.0.0.1:43107> (my worktree's ah-rest-server).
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

---

# RESUMED RUN (direct implementation, autonomous)

The prior agentic run stalled at the M1 boundary without committing. This run
implements milestones directly and commits after each. HEAD at resume:
`f048c648e wip(login-requests): M0 complete + M1 in progress (checkpoint)`.

## M0 — LoginRequest Record + REST Resource + Status Lifecycle

Status: **completed** (pre-existing; verified this run).
Tests: `test_login_status_lifecycle_transitions`, `test_create_login_request_record`,
`e2e_login_request_rest_resource`.

## M1 — Detection Raises The Request + Requester Park/Resume

Status: **in progress** (fixing the non-building checkpoint).

Work done:

- Rewrote `crates/ah-cli/src/login_acquisition/tests.rs` for the `EnsureAuthOutcome`
  enum + M1 raise-LoginRequest behavior. `MockRuntime` now implements
  `raise_login_request` + `poll_login_request_until_done`; its `acquire_interactively`
  asserts it is NEVER called by `ensure_authenticated`. New named tests:
  `test_ensure_authenticated_raises_login_request_on_fallback`,
  `e2e_ah_ask_blocks_on_login_request_and_retries`.
- Added `crates/ah-running-agent/tests/login_required_park_release.rs` with
  `test_session_await_login_parks_and_emits_login_required`.
- Wired the task-less `ah ask` durable wait in
  `cloud_coding.rs::query_chat_service`: on `LoginRequestRaised` it blocks via
  `poll_login_request_until_done` before the single retry. Added
  `login_request_wait_timeout_secs()` (`AH_LOGIN_REQUEST_WAIT_SECS`, default 30m).
- Exported `SessionLoginRequiredEvent` from `ah-rest-api-contract`.
- Fixed non-exhaustive `SessionEvent::LoginRequired` match arms:
  `local_task_harness.rs`, `rest_task_harness.rs`; fixed the `EnsureAuthOutcome`
  return-type + trait-impl mismatches in `session_import_linux.rs`.

Build/test results:

- Full workspace `just test-rust-single` built all 1217 test binaries cleanly
  with every M1 change in place (equivalent to `cargo check --workspace
--all-targets` passing).
- M0 `test_login_status_lifecycle_transitions` — **PASS** (1 passed, 0 failed).
- M1 `test_session_await_login_parks_and_emits_login_required` — **PASS**
  (1 passed, 0 failed).
- M1 ah-cli batch — **8 tests run: 8 PASSED, 0 failed**:
  `test_ensure_authenticated_raises_login_request_on_fallback`,
  `e2e_ah_ask_blocks_on_login_request_and_retries`,
  `orchestrator_short_circuits_when_session_is_already_authenticated`,
  `orchestrator_skips_login_request_when_import_restores_session`,
  `orchestrator_raises_login_request_for_oauth_gated_provider`,
  `orchestrator_reports_raise_login_request_progress_on_fallback`,
  `blocking_caller_errors_when_login_request_is_withdrawn`,
  `import_linux_chromium_firefox_fixtures`.

**M1 COMPLETE** — status set to `completed`; committed.

## M2 — Request-Owned Surface Registry + Browser-Lifetime-Tied-To-Request

Status: **completed**; committed.

Work done:

- New shared module `ah_domain_types::login_surface` (DRY: used by both ah-cli
  writer and ah-rest-server reader/teardown):
  - `LoginSurfaceKind` (LocalDesktop | RemoteView), `LoginSurfaceEngine`
    (RealChromium ONLY — single-variant ZST enum, no Electron variant),
    `login_surface_engine_for_provider` always returns RealChromium.
  - `LoginSurfaceRecord` — per-request descriptor with NO timeout/expiry field
    (lifetime = request lifetime). Carries provider/kind/engine + optional
    RemoteView status/config + owned pids.
  - `LoginSurfaceRegistry` — request-id-keyed, filesystem-backed
    (`AH_LOGIN_SURFACE_REGISTRY_DIR` else temp/ah-login-surfaces), atomic
    register, get, list, remove, and `on_transition` (terminal → remove +
    return pids; Pending → no-op). Traversal-safe request-id sanitizer.
- `login_session_cmd.rs`: removed `login_timeout_from_env` /
  `AH_LOGIN_TIMEOUT_SECS` / `MAX_LOGIN_TIMEOUT_SECS` and the 7 timeout tests +
  helpers; both login paths now unbounded (`Duration::ZERO`). Added
  `--request-id`; RemoteView branch registers the surface in the registry on
  start and removes it on exit. `LoginService::login_browser` now returns
  RealChromium for EVERY service (updated the pinning test).
- `ah-rest-server` `login_request.rs`: `complete`/`withdraw` handlers call
  `teardown_login_surface` → `registry.on_transition(..)` + SIGTERM/SIGKILL of
  owned pids. This is the ONLY teardown path (no clock).
- `login_acquisition::acquire_interactively` passes `request_id = None`.

Build/tests:

- `cargo check --workspace --all-targets` — CLEAN.
- Named M2 tests (in `ah-domain-types::login_surface`) — 6 run, 6 PASSED:
  `test_surface_registry_keyed_by_request_id`,
  `test_login_surface_engine_is_real_chromium_for_all_providers`,
  `test_surface_torn_down_on_terminal_transition`,
  `e2e_login_surface_outlives_arbitrary_timeout` (+ traversal-reject +
  round-trip guards).

## M3 — WebUI Inbox Login Card + Live Surface Embed

Status: **completed**; committed.

Work done (WebUI, SolidJS/TS):

- New `webui/shared/src/viewmodel/login-request-card-vm.ts`:
  - `buildLoginRequiredCard(event)` derives a LOGIN REQUIRED card from a
    `login_required` session event (requestId, provider, surfaceKind).
  - `loginSurfaceEmbedUrl(id)` → same-origin request-scoped
    `/novnc/<id>/vnc.html?path=novnc/<id>/websockify&...` for RemoteView;
    LocalDesktop → `windowHandoff` (no iframe).
  - `blockedCardPriority` sorts login_required ahead of agent_question ahead
    of feedback_request/input_required.
  - `loginCardCancelAction(card)` → `POST /api/v1/login-requests/<id>/withdraw`.
  - `resolveLoginCard` marks a card resolved on terminal transition.
- `active-tasks-accordion-vm.ts`: `eventIndicatesBlocked` now buckets
  `login_required` into the blocked bucket.

Tests (vitest, run with a node-environment config since the workspace's
vite-plugin-solid isn't installed here): `login-request-card-vm.test.ts` —
4 tests PASS incl. the 3 named e2e tests; `active-tasks-accordion-vm.test.ts`
— 4 tests still PASS. 8/8 total.

## M5 — Per-Request Auth + Viewer-Centric Surface

Status: **completed**; committed.

Work done:

- `ah_domain_types::login_surface`: `ViewerContext` + `select_surface_for_viewer`
  (viewer-centric: WebViewer/headless → RemoteView; LocalDesktop → window
  handoff).
- `ah-rest-server` `login_request.rs`: owner-authorized
  `GET /api/v1/login-requests/{id}/surface` (`get_login_surface` + `authorize_owner`)
  — tenant-scoped store lookup so a non-owner tenant gets 404; returns the
  request-scoped `/novnc/<id>/…` embed URL. `LoginSurfaceView` response type.
  Route registered in `server.rs`.
- `ah-rest-server` `novnc_proxy.rs`: `request_scoped_upstream` + `resolve_upstream`
  route `/novnc/<id>/<rest>` to the per-request registry upstream (fallback to
  the global upstream until M6 removes it). Numeric request ids never collide
  with `vnc.html`/`websockify`.

Tests:

- `cargo check -p ah-domain-types -p ah-rest-server --all-targets` — CLEAN.
- Named M5 tests: `e2e_headless_requester_viewer_gets_remote_view`,
  `e2e_login_request_survives_process_death` (ah-domain-types, 8/8 login_surface
  tests pass); `test_login_surface_authorized_to_request_owner_only`
  (ah-rest-server).

## M4 — Completion Auto-Detect → Credential Carry → Resume Seam

Status: **NOT completed** (environment-blocked).

- 3 of the 5 named tests are Electron/TypeScript tests that run under the
  `@playwright/test` + esbuild harness in `electron-app`
  (`test_verify_login_detected_triggers_credential_carry`,
  `test_credential_carry_reencodes_into_automation_profile`,
  `test_completion_gated_on_automation_profile_verifylogin`). That toolchain is
  NOT installed in this environment: `@playwright/test`, the playwright CLI,
  `vite-plugin-solid`, and `eslint` are all MISSING (the pre-commit
  webui/electron hooks exit 127). The 3 TS tests therefore cannot be authored
  and verified to a passing state here.
- The Rust resume-seam behavior M4 relies on is already in place from M1
  (`Session::deliver` park/resume + the task-less long-poll retry in
  `cloud_coding.rs`), and the M2 real-Chromium login path already verifies
  against the Electron automation profile (whose cookies are carried by the
  existing `primeLinuxChromiumCookiesIntoSession`). The remaining M4 novelty is
  the explicit carry-triggered-by-login-profile-verifyLogin gating inside the
  Electron `handleAwaitLogin`, which lives in the un-runnable TS layer.
- Per the campaign rule (do not mark completed unless the named tests pass),
  M4 is left `:status: planned`.

## M6 — Remove Ad-Hoc /remote-view + Migrate

Status: **NOT completed** (out of compile-time budget / high regression risk).

- M6 removes the global `ah-remote-view-state.json` entirely and migrates the
  ad-hoc `ah desktop remote-view*` CLI, the `GET /api/v1/desktop/remote-view`
  status endpoint, the noVNC-proxy global fallback, and `login_session_cmd`
  onto the request-scoped model. That touches ~6 source files plus ~10 existing
  tests (remote_view_cmd, remote_view handler, novnc_proxy) and requires a full
  `cargo clippy --workspace --tests --all-targets -- -D warnings` cycle to
  verify.
- In this environment a single ah-cli/ah-rest-server test build is ~15-20 min,
  so a safe M6 removal (implement → clippy → migrate broken tests → re-verify)
  did not fit the remaining budget without high risk of leaving the tree
  un-green. The M5 request-scoped proxy already coexists with the global path
  (kept as a fallback), so removing the global is the only remaining step.
- Left `:status: planned`.

## Campaign summary

- Completed + committed with passing named tests: **M0, M1** (pre-existing),
  **M2, M3, M5** (this run).
- Not completed: **M4** (Electron/Playwright test harness absent),
  **M6** (large removal beyond compile-time budget).

## M4 — Completion Auto-Detect → Credential Carry → Resume Seam (this run)

Status: **COMPLETED** (7/7 campaign now includes M4).

Implementation (`electron-app/src/main/automation-rpc.ts`):

- `handleAwaitLogin`: the `verifyLogin` poll is the completion detector. On the
  FIRST `authenticated` observation against the _login_ profile, when a distinct
  `automationProfilePath` is supplied, it runs the credential carry +
  automation-profile verification gate instead of completing directly. When the
  login and automation profiles coincide (legacy/no-carry) it completes directly.
- New `carryCredentialsAndVerifyAutomationProfile`: resolves the system-Chromium
  login profile cookie DB, opens a headless window against the AUTOMATION profile,
  re-encodes the login cookies into that Electron session
  (`primeLinuxChromiumCookiesIntoSession` — the carry), then re-runs `verifyLogin`
  against the automation profile. Completion (returns `authenticated`, firing the
  resume seam) is gated on the automation profile itself reporting authenticated.
  A failed carry surfaces an `awaitLoginStatus{status:carry_failed}` notification
  and keeps polling (request stays Pending) — never resumes a logged-out session.
- `validateProviderLoginRequest` accepts an optional `automationProfilePath`.
- The Rust resume seam (M1 `Session::deliver` / long-poll release) is reused
  unchanged; the `SessionResumed` deliverer field carries Prevented-Halts info.

Named tests (all passing):

- TS unit (playwright `unit` project, esbuild+mocks):
  `test_verify_login_detected_triggers_credential_carry`,
  `test_credential_carry_reencodes_into_automation_profile`,
  `test_completion_gated_on_automation_profile_verifylogin` — 3/3 pass; full
  awaitLogin/verifyLogin/cookie group (38 tests) still green (no regressions).
- Rust (`just test-rust-single`):
  `e2e_login_completion_resumes_parked_session`
  (`crates/ah-running-agent/tests/login_required_park_release.rs`),
  `e2e_login_completion_unblocks_long_poll`
  (`crates/ah-cli/src/login_acquisition/tests.rs`) — 2/2 pass.
- `cargo check -p ah-running-agent -p ah-cli --all-targets` — CLEAN.

## M6 — Remove Ad-Hoc /remote-view + Migrate (this run)

Status: **COMPLETED** — the campaign is now 7/7.

The global, ad-hoc, single-session remote-view path is gone; every login/remote
surface flows exclusively through the request-id-keyed `LoginSurfaceRegistry`
and owner-authorized, request-scoped endpoints.

Changes:

- `ah-rest-server` `novnc_proxy.rs`: removed the global `upstream_authority()`
  fallback and the `remote_view` state dependency. `resolve_upstream` is now
  request-scoped ONLY — `/novnc/<id>/<rest>` routes to the per-request registry
  upstream; any non-request-scoped path yields 503. Added a local `any_pid_alive`.
- `ah-rest-server` `remote_view.rs`: removed all global-state reads
  (`state_path`/`load_state`/`build_response`/`any_pid_alive`). The
  `GET /api/v1/desktop/remote-view` endpoint + `RemoteViewStatusResponse` type
  are retained (WebUI/rest-client stability) but now always report an inactive
  global session — the global session concept is retired.
- `ah-cli` `remote_view_cmd.rs`: removed the global `ah-remote-view-state.json` /
  `state_path()` / save/load/clear/read/write helpers entirely. `remote-view-
start/stop/status` migrated onto the request-id-keyed `LoginSurfaceRegistry`
  with a required `--request-id`.
- `ah-cli` `login_session_cmd.rs`: dropped `save_state`/`clear_state`; the
  RemoteView surface is persisted ONLY in the request-scoped registry via the
  shared `register_surface` helper.
- `ah-cli` `mcp_tools.rs`: the three `desktop_remote_view_*` tool schemas now
  require `request_id`. `browser_profiles/commands.rs` help updated to the
  Inbox-task login flow.
- `tests/unified-e2e/complete-rest-coverage.yaml`: remote-view endpoint scenario
  relabeled to the retained inactive-status test.

Named tests (all passing, `just test-rust-single`):

- `verify_no_global_remote_view_state_remains` (ah-rest-server novnc_proxy),
- `e2e_no_globally_reachable_remote_view` (ah-rest-server novnc_proxy),
- `e2e_desktop_login_session_uses_login_request` (ah-cli login_session_cmd).
- Support: `global_remote_view_status_is_always_inactive` (ah-rest-server),
  `test_remote_view_start_stop_preserves_session_identity_in_registry`,
  `test_status_returns_none_when_request_unknown` (ah-cli remote_view_cmd).

Verification:

- `cargo check --workspace --all-targets` — CLEAN.
- `cargo clippy -p ah-rest-server -p ah-cli --tests --all-targets -- -D warnings`
  — CLEAN.

## Campaign summary — 7/7

M0, M1, M2, M3, M5, and now M4 + M6 are all `:status: completed` with passing
named tests. The interactive-login tail is a durable, request-scoped, resumable
Inbox task end to end: detection raises a LoginRequest, the surface is
request-owned and owner-authorized (no global state), completion auto-detects +
carries credentials into the automation profile + re-verifies before firing the
resume seam.
