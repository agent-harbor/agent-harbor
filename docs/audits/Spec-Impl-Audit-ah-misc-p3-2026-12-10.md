# Spec-vs-implementation audit: ah-misc part 3 (REST-Service/API.md, chunk 1 of 4), 2026-12-10

Cloud task `audit-ah-misc-p3`, group `ah-misc`, part 3 of 7. Method: code
reading, `rg`, `git log` and `git blame` over the trees below. Nothing was
built or run. Four section auditors (Opus, high effort) read one range each;
the lead merged their findings, de-duplicated them and re-checked every filed
finding against the code.

Classes: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

## Trees read

| Repository | Ref | SHA | Use |
|---|---|---|---|
| agent-harbor | `origin/agents` at start | `e6e2e741a2737f44754b779569f06912d4ad78c5` | spec and code (cited `@e6e2e741a2`) |
| agent-harbor | `origin/agents` before the push | `3f2dea326cbfd3d554757886b72cf00d32616b91` | no change since `e6e2e741a2` to `specs/REST-Service/API.md`, `crates/ah-rest-server`, `crates/ah-rest-api-contract`, `crates/ah-cli/src/{agent,server}`, `crates/ah-local-db`, `crates/ah-domain-types`, `crates/ah-server`, `crates/llm-api-proxy/src/main.rs` |
| platform | submodule pin at `origin/agents` | `863cec96bb20846a939436a0b5968305581435d1` | hosted platform (cited `@863cec96bb`) |
| platform | its own `agents` tip (newer) | `10a869de5d13a220d8a85b9eb43a7bb81474e28d` | checked for task, session and account-picker route overrides; none in this chunk's routes |

## Scope

`specs/REST-Service/API.md`, from `## Agent Harbor REST Service — Purpose and
Specification` (line 1) through the end of `#### Task-level Pause / Resume /
Stop` (line 3046), 213,190 bytes. Read in full. The other chunks of the file
belong to other tasks.

The earlier spec-review campaign lists the `rest-service-api` cluster only as
`ready`
(`milestones/2026-11-25-Spec-Review-Campaign.data/master-table-v2.md:133`). It
recorded no findings for this cluster.

## Per section

| Lines | Sections | Checked | Impl. | DIFFERS | MISSING | UNSPEC. | CONTRA. |
|---|---|---|---|---|---|---|---|
| 1–803 | Purpose … Implementation campaign | ~62 | ~46 | 5 | 1 | 3 | 1 |
| 804–1523 | Core Concepts … Per-task tool allow-list | ~95 | ~83 | 6 | 2 | ~8 | 2 |
| 1524–2177 | List Tasks … Pause / Resume | ~150 | ~135 | 7 | 1 | 8 | 1 |
| 2178–3046 | Switch Session Account … Task-level Pause / Resume / Stop | ~110 | ~95 | 5 | 0 | 8 | 3 |

In lines 1–803, nine statement groups were not filed because they are planned,
proposed or deferred (see "Not filed" below). Counts are approximate where a
paragraph holds several statements.

Parts checked only lightly, so they are not counted as clean:

- the snapshot LRU and the provisioning mutex of the Task Execution Workflow (1390–1419);
- the screen-snapshot rebuild of the terminal backlog, and the recorder's 256-chunk watcher drop;
- the `total` "+ newest 1,000 recording-only sessions" rule;
- the context-breakdown counting arithmetic (constants, labels and wire names were checked);
- the stop and cancel paragraph at every launch phase (line 3000);
- the WebUI four-slot HTTP/1.1 fallback.

## Filed issues

Security findings come first.

| Issue | Class | Severity | Section (API.md line) |
|---|---|---|---|
| `issues/2026-12-10-task-sub-routes-skip-the-team-scope-so-another-team-can-read-and-stop-a-team-owned-tasks-sessions.org` | DIFFERS, **security** | high | Task-level Pause/Resume/Stop 2992, 3045; Get Session 2078 |
| `issues/2026-12-10-the-account-picker-answers-any-org-member-for-another-users-session.org` | DIFFERS, **security** | medium | Account Picker Items 2236–2239, 2310 |
| `issues/2026-12-10-a-task-routed-to-a-connected-server-carries-its-tool-allow-list-to-a-server-that-may-drop-it.org` | DIFFERS, **security** | medium | Per-task tool allow-list 1434–1437, 1443–1444 |
| `issues/2026-12-10-fleet-required-hosts-reports-a-pin-but-never-places-the-session.org` | DIFFERS + CONTRADICTS | medium | Create Task 1084, 1095, 1104, 1113 |
| `issues/2026-12-10-a-dropped-executor-connection-or-stopped-vm-answers-a-generic-503-without-the-executor-unreachable-body.org` | DIFFERS | medium | Where session data lives 112–119 |
| `issues/2026-12-10-get-session-carries-no-changes-or-completedat-for-a-completed-session.org` | MISSING | medium | Get Session 2066, 2090–2111 |
| `issues/2026-12-10-the-daemon-answers-a-local-session-whose-capture-wrapper-ended-503-holder-unreachable-not-410-session-ended.org` | DIFFERS | low | Context Breakdown 2373–2376, 2529–2531 |
| `issues/2026-12-10-platform-capabilities-auth-is-false-on-a-hub-that-requires-sign-in.org` | DIFFERS | low | Platform Capabilities 952 |
| `issues/2026-12-10-daemon-vm-launchers-send-an-empty-break-glass-key-instead-of-a-per-vm-ephemeral-keypair.org` | MISSING | low | Credential bootstrap 595–604 |
| `issues/2026-12-10-the-local-servers-executor-ca-is-ephemeral-although-api-md-says-it-persists-under-xdg-config.org` | DIFFERS + CONTRADICTS, owner decision | medium | Single-topology 510–516 |
| `issues/2026-12-10-api-md-says-executors-push-recordings-over-the-enrollment-channel-but-they-upload-over-https-with-a-recording-token.org` | CONTRADICTS, owner decision | medium | Where session data lives 48–54; enrollment channel 425–426, 438–440 |
| `issues/2026-12-10-the-camelcase-projectid-devcontainerpath-and-displayname-api-md-names-are-snake-case-on-the-wire-and-silently-dropped.org` | DIFFERS, owner decision | medium | API Conventions 834; Create Task 999–1010, 1157; List Sessions 1683 |

## Skipped: already recorded

| Finding | Record |
|---|---|
| `secretShielding` on `POST /api/v1/tasks` is parsed and never applied (API.md 1271) | `origin/audit/ah-top-6b-1210:issues/2026-12-10-the-rest-secretshielding-session-parameter-is-parsed-and-never-applied.org` |
| `strict` with monitoring off is not refused with `409` (API.md 1272) | `origin/audit/ah-top-6b-1210:issues/2026-12-10-secret-shield-strict-with-no-monitoring-is-not-rejected.org` |
| `output.strict` does not exist (API.md 1149) | `origin/audit/ah-top-6b-1210:issues/2026-12-10-post-api-v1-tasks-has-no-output-strict-field-so-a-strict-request-silently-falls-back.org` |
| `output.format` and `output.flavor` have no defaults (API.md 1146–1147) | `origin/audit/ah-top-6b-1210:issues/2026-12-10-rest-output-format-and-flavor-are-required-though-output-modes-gives-them-defaults.org` |
| Fleet-requirements `409`: no `requirements` object | `origin/audit/ah-top-6a-1210:issues/2026-12-10-the-fleet-requirements-unmet-409-carries-no-requirements-object-so-a-client-cannot-read-which-os-or-host-is-short.org` |
| `multi-os` vs `multiOs` | `origin/audit/ah-top-6a-1210:issues/2026-12-10-multi-os-testing-spells-the-fleet-mode-multi-os-but-the-api-and-server-accept-only-multios.org` (API.md matches the code) |
| `delivery` is stored and never applied | `issues/2026-10-01-rest-task-delivery-is-stored-but-never-applied.org` |
| A branch or fork does not inherit Extensions | `issues/2026-10-29-a-branch-or-fork-of-a-session-does-not-inherit-its-parents-extensions.org` |
| Hosted placement drops Extensions | `issues/2026-11-28-remote-hand-offs-and-hosted-placement-drop-a-tasks-extension-selection.org` |
| A task list page loads every session row of the tenant | `issues/2026-12-01-a-task-list-page-loads-every-session-row-of-the-tenant-so-its-cost-grows-with-the-whole-history.org` |
| Session-list and inbox hot-path cost at fleet scale | `issues/2026-11-27-the-session-list-cannot-serve-a-large-fleet*.org`, `issues/2026-11-17-a-cold-session-list-page*.org` |
| Pause answers `paused` while the agent keeps running | `issues/2026-12-07-pausing-a-daemon-launched-session-answers-paused-while-its-agent-keeps-running.org` |
| Stop does not reach the hosted agent | `issues/2026-10-17-stopping-a-hosted-agent-session-never-stops-its-agent-on-the-executor.org` |
| Placed session's terminal gets binary frames | `issues/2026-11-04-the-webui-terminal-of-a-placed-or-direct-session-paints-nothing-because-the-server-sends-it-binary-frames.org` |
| Hosted logs route answers `executor_unreachable` | `issues/2026-10-20-the-session-logs-route-answers-executor-unreachable-for-a-hosted-session.org` |
| Load balancer `limit_conn addr 10` | `issues/2026-11-30-the-load-balancer-caps-each-client-address-at-ten-concurrent-requests-below-the-hubs-per-credential-stream-budget.org` |
| Load balancer logs share tokens | `issues/2026-11-30-the-load-balancer-writes-share-tokens-to-its-access-log-in-the-request-line.org` |
| Usage summary never answers `503 holder_unreachable` | `issues/2026-11-14-usage-summary-holder-unreachable-has-no-hub-side-local-mitm-signal.org` |
| Picker `pinned` only from `settings.account` | `issues/2026-11-12-the-account-picker-reports-pinned-only-for-a-launch-that-named-its-account-through-agents-settings.org` |
| Picker cannot tell which repository policy applies | `issues/2026-11-12-the-account-picker-cannot-tell-the-hub-which-repository-policy-applies-to-a-launch-by-url.org` |

## Not filed: planned, proposed or deferred

- HPA-AREQ3 and HPA-AREQ4 (☐ Proposed), and the FES-M2 SSE amendment.
- The hot-path architecture (roster, per-topic fan-out, `lagged`, ring-buffer late join, indexed history, group commit, `503`/`Retry-After` backpressure) and the HPA-AREQ2 measurements. These are HHP-M2 to M7, `:status: planned`, in `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org:368-666`.
- The live event tail over the enrollment channel, `BranchStatus`/`BranchDiff` dispatch and `logs?live=true`. These are deferred in `milestones/Executor-Enrollment.plan.org:2438, 2476, 2486`.
- Socket activation (deferred to LR3, `milestones/Legacy-Retirement-Integration.plan.org:111, 187`) and Windows SCM activation (stub, `:192`).
- The MS track (`ah agent inject-into-parent`, `POST /executors/sandbox-attach`). The plan is at discovery stage (`milestones/Managed-Agent-Sandbox-Executor.plan.org:7-8`).
- "One process per role". The spec itself says this is "not reached yet" (API.md 482–486).
- The 2026-11-30 OpenAPI-routes amendment and the 2026-12-01 "no sandbox ⇒ unrestricted" amendment (Proposed).
- The Interrupt the Current Turn route (Proposed text; the code matches it), the four command routes relayed to another machine (☐), and the direct-session interrupt relay ("Not yet").
- The `managerFeed` subsection (☐ Proposed, but shipped; see the Status-line corrections) and the two `[status:proposed]` bullets of Switch Session Account (also shipped).
- `usage-summary.keep-alive-millis` removal is a follow-up for the operator (`milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org:2077`). The fleet hub TLS front is infra #2387.

## Status-line corrections (for the owner; nothing edited)

- API.md 1701–1720: `status` comma lists, `400` for an unknown value, and `nextPage` with `after` are marked `[status:proposed]`. They shipped (`session_list_filters.rs`, commit `9f4a65e490`; `session_list_next_page`, `handlers/sessions.rs:5763-5803`).
- API.md 1722–1745: the `handle`, `manager` and `parentSessionId` filters are marked `[status:proposed]`. They shipped in `2917a6388c` (`FilterQuery`, `types.rs:11780-11795`).
- API.md 2017: "store failed → `503`" is marked `[status:proposed]`. It shipped (`session_handles.rs:1366-1384`, `2917a6388c`).
- API.md 2128: "Today no route does this" is stale. `POST /api/v1/sessions/{id}/interrupt` is routed (`server.rs:2791`).
- API.md 2204 and 2208: both Switch Session Account `[status:proposed]` bullets are shipped, in `c44706fc15` (`account_switch.rs:159-312`, `llm-api-proxy/src/remote/injection.rs:3580-3659`).
- API.md 2333: `managerFeed` "☐ Proposed (2026-11-15)" shipped in `1ce00e3c70` (`validate_manager_feed`, `handlers/tasks.rs:1162-1197`).
- API.md 724–733: the "implementation status, 2026-06" note says M4–M6 ship the SSH `-R` and `--dir` interim transport, which LR deleted on 2026-06-11 (see LR bullet 773–784 and `legacy_files_removed.rs`).
- API.md 708 and 737: the heading says "five tracks", while the text and the table have six.
- API.md 745: the LR row "(track plan deferred …)" is stale. The LR plan exists and is completed.
- API.md 800–803: the track-ordering paragraph ("LR removing the legacy code last …") is stale.
- API.md 757–761: the LS bullet's "Drops the Tart `--dir` credential-mount manifest" was done by LR4. Per-session credentials ship as the `ExecuteAgent` `credential_reference`.
- API.md 532–543: says "Two activation channels are supported". Only the supervisor-start channel exists, and the socket-activation deferral to LR3 is orphaned because LR3 is complete.
- `milestones/REST-Service/REST-Service.status.md:733, :769`: Milestones 15 (`ah agent access-point`) and 16 (`ah agent enroll`) say "Not Started". The QUIC control plane, HTTP CONNECT and the enroll commands exist.
- `milestones/Complete-REST-API.milestones.org:245-248`: M3 "runs only on the requested executor" is marked passing on a test that checks only the response (see the `fleet.requiredHosts` issue).
- `milestones/Outbound-Secret-Shielding.milestones.org:5, 42`: "Feature complete" with a REST surface that is parse-only (already filed on `audit/ah-top-6b-1210`).
- `issues/2026-10-02-rest-task-creation-silently-ignores-extensions-and-idempotency-key.org` is still `:status: open`, but both halves are fixed at the tip (`types.rs:2702` `extensions`; `handlers/tasks.rs:1422-1437` and admission).

## Unspecified behaviour noticed (ledger only)

- `GET /tasks` takes a `loop_type` filter and has no default cap without `limit`. `next_page` is omitted, not `null`.
- The task-session DAG sessions carry `task_id`, `agent`, `labels`, `result`, `startingPointSelection` and `startingPointFallbackReason`. `GET /tasks/{id}/sessions` answers `200 {sessions: [], total: 0}` for an id that names a standalone session (compatibility shim `96e6b7fbdb`), and that lookup is not team-scoped.
- `/pty` sends `CommandChunk` frames as `type: terminal`, and every other message, including `PtyExit`, as `event: pty` with `data: {}`.
- The terminal WebSocket accepts `observer=`, `readonly=` and `framing=passthrough`. On the local path, `backlog=<bytes>` is not sliced.
- The command routes can answer `409 already_with_person`. `perPage=0` asks for the unbounded list. `DELETE /sessions/{id}` answers `200` with an empty body.
- Capabilities also return `byoExecutors`, `orgAccess` and `sharing`. The create-task response carries `phase`, `executive_summary`, `elapsed_ms` and `origins`. An idempotent retry's `200` omits `fleet`. `Idempotency-Key` must be 1–255 visible ASCII.
- Problem documents are `application/json`. Only the reserved-path `404` is `application/problem+json`. No body carries `charset=utf-8`.
- The connected-server task route bypasses every local validation (see the allow-list issue).
- `SessionStatus` also has `interrupted` and `paused_by_budget`, which "Lifecycle States" omits.
- A launch account choice is refused with `400` for ACP, executor-placed and orchestrated entries (`handlers/tasks.rs:1112-1149`).
- Account switch: a body over 4 KiB gets `413`. Account picker: `403` without the `account-limits` grant, `503` when the registry is unreadable.
- `PATCH /sessions/{id}` relays to a connected fleet server. A rename is not rolled back when the priority change then fails.
- Task control: the `502` body has `failedSessions`. Pause and resume need a JSON body.
- Default CORS lists no `PATCH`.
- The executor-control QUIC idle timeout is 6 h, with a 15 s keep-alive. The pull-RPC message cap is 8 MiB. The SSH tunnel goes through an HTTP CONNECT listener (`--fleet-connect-listen`).

## Questions for the owner

1. The session-object field names (`taskId`/`startedAt` in the DAG example, top-level `prompt`/`repo`/`delivery` in "Session Object Structure"; the wire has `task_id`, `started_at`, `task.prompt`, `vcs`): amend the spec to the wire, which every client already follows?
2. Usage summary and watch admit every member the row rules admit (API.md 2715), while 2559 says their authorization is "the same as" the context breakdown, which admits only the launcher. Which one is intended?
3. `fleet.requiredHosts` against `labels["agentHarbor.executorId"]`: which is the one way to pin an executor (API.md 1084 vs 1104)?
4. Task control: is `200` with `partial` meant for failures that are not transport errors? Today any mixed result is `502`.
5. Should `requires` bind a task's own sessions on a single-host, non-BYO deployment? Today it is only registered.
6. The local fallback for server-resident sessions (`ExecutorRoute::Local`) against "no parallel loopback shortcut … One path, used everywhere" (API.md 429–433, 571–577): is the fallback within the "not reached yet" caveat?
7. The bootstrap JWT carries neither the server URL nor the SPIFFE ID that API.md 664–667 scopes it to (`BootstrapTokenClaims`, `enrollment/tokens.rs:68-130`). They travel beside it in the carrier. Is carrier-level scoping enough?
8. The proposed 2026-12-01 "no sandbox ⇒ unrestricted" amendment contradicts the `sandbox` bullet (API.md 1239, default profile `local`), and the code follows the bullet. Which one is intended?

## Extra gaps over the cap (verified or reported, not filed)

| Finding | Class | Severity | Evidence |
|---|---|---|---|
| The task-session DAG uses `task_id`, `started_at` and `ended_at` and omits nulls; the spec shows camelCase and `null` (API.md 1612–1650) | DIFFERS | low | `TaskSessionsResponse`/`TaskSessionInfo`, `types.rs:13413-13460`; the OpenAPI and the JS client agree with the code |
| "Session Object Structure" lists `prompt`, `repo` and `delivery` and orders by `startedAt`; the wire has `task.prompt`, `vcs`, no `delivery` and `started_at` (API.md 1756, 1771–1780; also Data Model 878–883) | DIFFERS + CONTRADICTS | low | `Session`, `types.rs:3286-3380` |
| The DAG still emits role `startup`, which the spec collapsed into `manager` (API.md 1640) | DIFFERS | low | `task_session_response_role`, `handlers/tasks.rs:5205-5221`, and its own test |
| `recent_events` is kept for ended sessions; spec says empty (API.md 1766–1768) | DIFFERS | low | `handlers/sessions.rs:2336-2339`; the WebUI depends on it |
| The terminal attach refusals: `503 executor_unreachable` does not name the machine or its last-seen time, and `409`/`403` from the server-side gate are Problem+JSON without `no_live_execution`/`attach_forbidden` (API.md 1916–1919) | DIFFERS | low | `executor_unreachable_response`, `sessions.rs:9133-9140`; `gate_attach_permission`, `:16455-16466` |
| `GET /tasks/{id}/sessions` answers `200` for a standalone session id (API.md 1651) | DIFFERS | low | `get_task_sessions`, `tasks.rs:5072-5089` |
| Task pause and resume ignore `reason` and `message`, which the spec says are forwarded "as the analogous field" (API.md 3017); the per-session routes take no body, so there is no such field | CONTRADICTS | low | `pause_task`/`resume_task`, `tasks.rs:4852-4870` |
| Usage summary and context breakdown are specified with one authorization but admit different callers (API.md 2559 vs 2715) | CONTRADICTS | medium | `usage_summary::authorize`, `usage_summary.rs:101-162`; `proxy_session_access`, `context_breakdown.rs:233-259` |
| Update Session says "Today that is only `priority`", but `PATCH` also renames (API.md 2949 vs 4979) | CONTRADICTS | low | `UpdateSessionRequest.name`, `types.rs:4376-4382`; `update_session`, `sessions.rs:11401-11436` |
| The removed usage-summary stream is still specified as live and as the HTTP/1.1 fallback (API.md 2731–2734 vs 2756–2800, 2912) | CONTRADICTS | low | `server.rs:5662-5669`; `webui/app/src/pages/task-details/live-services.ts:145-153` |
| Context breakdown and usage summary omit `charset=utf-8` (API.md 2364, 2551) | DIFFERS | low | axum `Json` |
| Task control answers `502` for failures that are not transport errors (API.md 3045 vs 3039) | DIFFERS | low | `task_lifecycle_fanout`, `tasks.rs:4806-4820` |
| `llmProvider.apiStyle` and `statistics` have no effect on the server's launch (API.md 1201, 1228, 1231) | DIFFERS | medium (medium confidence) | `requires_proxy`, `types.rs:2996`, never called; `append_rest_provider_cli_args`, `executor.rs:2122-2135` |
| RBAC roles `admin`/`operator`/`viewer` disagree with Organizations-and-Teams (API.md 824) | CONTRADICTS | low | `crates/ah-local-db/src/team_members.rs:84-92` |
| The Architecture Overview describes an SSR proxy in front of `/api/v1` that `ah webui` no longer runs (API.md 22 vs 849–852) | CONTRADICTS | low | `crates/ah-cli/src/webui.rs:4-19`, `webui_assets.rs:4-9` |
| Branch routes are spelled `/agentharborfs/branches/{id}/…` (API.md 124–125); they are `/branches/{id}/…` | DIFFERS | low | `server.rs:2314, 2323` |
| Stale protocol identifiers: `LaunchSession`, `PauseSession`, `DispatchProcess`, `OpenTcp`, `session_secrets`, `/var/lib/ah/enrollment.json` (API.md 420–445, 676, 683–686, 757–761) | DIFFERS | low | `PullRpcRequest`, `crates/ah-executor-control-proto/src/lib.rs:232-543`; `crates/ah-cloud-bootstrap/src/lib.rs:69` |

## Out-of-scope candidates

| Candidate | Owning group |
|---|---|
| The team-scope rule of the filed security issue is also `specs/Organizations-and-Teams.md:142-144` | ah-top |
| `specs/WebUI-PRD.md:4217-4218` repeats the SSR-proxy architecture | ah-top |
| `specs/Executor-Enrollment.md:1307, 1330, 1813-1815, 2029` define `DispatchProcess`, `PauseSession` and `OpenTcp`, which the proto lacks | ah-top |
| `specs/Cloud-VM-Bootstrap-Wire.md:117-123` has the ephemeral creator-key requirement | ah-top |
| `specs/Platform-Login-and-Credential-Sync.md:969` says `/platform/capabilities` is gated with `401`; API.md 930 and the code say always `200` | ah-top |
| `ah task --executor` sends `fleet.required_hosts` (`crates/ah-cli/src/task.rs:1314`), affected by the `fleet.requiredHosts` issue | ah-cli |
| The `backlog=<bytes>` semantics on local attachments, and executor-side keystroke dropping | ah-top (Executor-Enrollment §6.3) |
| The ACP client's group-retirement escalation and adapter pooling (API.md 3002) | ah-top (ACP.md) |
| The `pauseMechanism` semantics (names match `crates/ah-proc-contain/src/traits.rs:66-68`) | ah-top (Agent-Session-Supervision.md) |
