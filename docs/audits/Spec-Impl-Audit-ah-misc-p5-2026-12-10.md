# Spec-vs-implementation audit: ah-misc part 5/7, 2026-12-10

Cloud task `audit-ah-misc-p5`. Scope: `specs/REST-Service/API.md` from `#### Feedback`
(line 5602) through the end of `#### Workspace Delta Application` (line 9438), chunk 3 of 4
of that file. No other document is in scope.

Method: code reading, `rg`, `git log` and `git blame` only. Nothing was built or run. Six
read-only sub-agents (Opus 5.5, high effort) each audited one section range. Their counts are
reported below. Every filed finding was re-checked against the code by hand before it was filed.

## SHAs read

| Repository | Ref | SHA | Use |
|---|---|---|---|
| agent-harbor | `origin/agents` at start | `e6e2e741a2737f44754b779569f06912d4ad78c5` | spec and code (all citations `@e6e2e741a2`) |
| agent-harbor | `origin/agents` re-fetched before commit | `644311274d6c106cc8c88139648c532a0325a203` | no change to `specs/REST-Service/API.md`, `crates/ah-rest-server`, `crates/ah-rest-api-contract` or `issues/` since `e6e2e741a2` |
| agent-harbor/platform | submodule pin at `e6e2e741a2` | `863cec96bb20846a939436a0b5968305581435d1` | hosted platform, read where a statement is hosted-specific |
| agent-harbor/platform | `agents` tip | `10a869de5d13a220d8a85b9eb43a7bb81474e28d` | same |

No statement in the range turned out to need the platform tree. The hosted arms of the routes
in this chunk are in `crates/ah-rest-server` (for example `hosted_placement.rs` and
`context_files.rs` `hosted::*`). The platform was attached and checked out, but no finding
depends on it.

Fleet audit branches searched for duplicates: `origin/audit/ah-top-4b-1210`,
`origin/audit/ah-top-6a-1210` and `origin/audit/ah-top-6b-1210`.

## Per-section results

Counts are statements checked, then implemented / DIFFERS / MISSING / UNSPECIFIED /
CONTRADICTS. Statements marked planned, proposed or not built are not counted as gaps.

| Lines | Sections | Checked | I / D / M / U / C | Filed |
|---|---|---|---|---|
| 5602–6344 | Feedback: create, content directory, serve, list/get/respond/withdraw, held prompt, answer a held question, UI file actions | 95 | 66 / 17 / 3 / 4 / 1 | 3 |
| 6345–7159 | Milestone Progress, Task Diff, Feature Catalog, Task Context Files, User Preferences, Direct Sandbox Jobs, Executor Fleet | 149 | 129 / 10 / 2 / 8 / 5 | 3 |
| 7160–7574 | Manager Agent: status, seeded baseline, channels, voice descriptors, thinking assistants, push, voice/calls, SDK notifications | 121 | 97 / 11 / 1 / 8 / 0 | 3 |
| 7575–8075 | AREQ Ledger, Manager Conversations, Active branches, Changes | ~121 | 105 / 10 / 1 / 1 / 2 | 1 |
| 8076–8779 | TaskOrchestrationSDK, Semantic Search, File Operations, Chat Sessions, Timeline/Time-Travel, Tool Execution Pipelines (planned), Event Ingestion | 117 | 103 / 7 / 1 / 4 / 3 | 1 |
| 8780–9438 | Capability Discovery, Repository Branches/Files/Autocomplete, Composer Autocomplete, Prompt History, Starting Points, Workspaces, Workspace Delta Application | 142 | 114 / 24 / 2 / 5 / 0 | 1 (+ the 6987/8818 contradiction, counted above) |

Partly read (do not count as clean):

- 6505–6644, the snapshot/branch/AgentHarborFS/M10 block under Task Diff, was sampled. Every
  route is registered, and status codes and security claims were checked. Manifest, import and
  prefetch detail was not checked exhaustively; it is owned in depth by
  `specs/AgentHarborFS/` (ah-ahfs).
- User Preferences: "an SDK token is refused" was not traced through the auth middleware.
- AREQ § "A Manager's credential": FM23 steps 4b/5 (dispatch mint, `ResumeAgent` sealing) were
  located by symbol but not traced end to end.
- TaskOrchestrationSDK: the `executor.connected` unmet reason, sub-session finalization and the
  hosted name claim were not verified in depth.
- Feedback amendments of 2026-12-01 and 2026-12-04 (ACP held gates, confirmed links): their
  symbols exist but were not traced end to end.

### Filed

| # | Lines | Class | Severity | Issue |
|---|---|---|---|---|
| 1 | 6654, 6728 | DIFFERS | medium (security) | `issues/2026-12-10-a-context-file-put-writes-through-a-symbolic-link-planted-at-its-temp-path.org` |
| 2 | 7736–7741, 7806 | DIFFERS | medium (security) | `issues/2026-12-10-a-manager-token-posts-conversation-turns-as-the-operator.org` |
| 3 | 7283, 7315 | DIFFERS | medium (security) | `issues/2026-12-10-manager-channel-responses-echo-the-telegram-webhook-secret-token-and-a-webhook-channels-secret.org` |
| 4 | 8820, 8830 | DIFFERS | medium (security) | `issues/2026-12-10-a-branch-can-be-created-on-an-executor-the-callers-listing-marks-unusable.org` |
| 5 | 5679–5681 | MISSING | medium | `issues/2026-12-10-a-feedback-requests-timeout-is-never-applied-and-no-request-ever-expires.org` |
| 6 | 7350, 7535–7537 | DIFFERS | medium | `issues/2026-12-10-a-channel-test-and-a-non-critical-manager-notification-go-only-to-the-built-in-cli-channel.org` |
| 7 | 5926–5928 | MISSING | medium | `issues/2026-12-10-answering-a-feedback-request-never-appends-to-the-tasks-feedback-log-in-the-milestone-file.org` |
| 8 | 6987–7158 vs 8818–8935 | CONTRADICTS | medium (owner decision) | `issues/2026-12-10-the-rest-api-spec-defines-the-executor-list-summary-and-fleet-availability-routes-twice-and-the-code-matches-neither-fully.org` |
| 9 | 7251–7367 | DIFFERS | medium (owner decision) | `issues/2026-12-10-the-manager-channel-routes-serve-a-different-wire-contract-than-the-rest-api-spec-documents.org` |
| 10 | 6008–6012 | DIFFERS | low | `issues/2026-12-10-withdrawing-a-feedback-request-twice-or-after-its-answer-is-400-not-idempotent-or-409.org` |
| 11 | 6716 | DIFFERS | low | `issues/2026-12-10-a-context-file-put-with-the-servers-own-last-modified-as-if-unmodified-since-is-refused-412.org` |
| 12 | 8491–8512 | DIFFERS | low | `issues/2026-12-10-a-session-moment-created-with-a-type-reads-back-as-type-user.org` |

### Skipped because already recorded

- 6223, replaying an accepted answer to a parked question is delivered again: covered by
  `issues/2026-11-24-a-persons-answer-to-a-held-question-from-the-webui-is-never-delivered.org`
  (open; it plans `answer_route_replay_is_not_a_conflict`).
- 6410, `pendingFeedback` is always `[]` (`handlers/milestones.rs:132-133`): open item
  `milestones/Unified-E2E-Implementation.milestones.org:507`.
- 7994–7996, settle is not refused while a fork's feedback is open: filed by audit ah-top-6a,
  `issues/2026-12-10-settling-a-manager-conversation-is-not-refused-while-a-feedback-request-in-it-is-open.org`
  (branch `origin/audit/ah-top-6a-1210`).
- 8765, leader event `seq` identity, dedup and ack: open item
  `milestones/Multi-OS-Testing.status.md:693`.
- Part of #5: `issues/2026-10-20-the-m17-custom-form-feedback-e2e-answers-a-request-that-expired-in-may.org`
  notes that `expire_overdue` has no production caller. It does not record the missing parse,
  default or event.

### Extra gaps over the cap (verified only by the sub-agent unless marked; not filed)

Feedback (5602–6344):

- 5708: create answers `200` with a reduced body (`CreateFeedbackResponse`, `types.rs:15105`), not
  `201` with the request echoed (test `feedback_channel_symmetry.rs:202` pins `200`).
- 5914–5923, 6016: no `respondedBy`/`respondedAt` on respond, no `withdrawnAt` on withdraw.
- 5857–5861: list takes `limit`/`offset`, not `page`/`perPage` (default 20); `total` is the page
  length (`feedback.rs:1005`); an invalid `status`/`type` filter is dropped silently.
- 5801, 5810–5818: content upload and list field names differ (`sizeBytes`, `items`,
  `totalSizeBytes`).
- 5785–5790: unknown extensions get `415` (`feedback_content_type`, `feedback.rs:320-349`) rather
  than `application/octet-stream`; the request Content-Type is not kept.
- 5849–5851: `feedback-client.js` is `public, no-cache` and unversioned (deliberate in c54b1d0e2c;
  the spec was not updated).
- 5750–5752: an upload alone does not add `links.content` (`build_feedback_links`).
- 5658: `type` is "required" but defaults to `question` (`types.rs:13940`).
- 6195–6202: the held-question answer body lacks `deliverer` (feedback path) or `status` (native
  path).
- 5663 vs 5795: CONTRADICTS. The per-request cap is 50 MiB at 5663 and 500 MiB at 5795; the code
  and Agent-Feedback.md use 500.

Milestone Progress to Executor Fleet (6345–7159):

- 6545: `X-AH-Idempotent` for BranchFS mkdir is not implemented (verified: the header string occurs
  nowhere in `crates/`; `agentharborfs_snapshots.rs` `CreateDirectory` is always `409` on an
  existing path).
- 6496–6500, 6519: the legacy task diff aggregates AgentHarborFS branch diffs first, with
  `untrackedFiles: []` in that arm (`tasks.rs:5428-5433`, `5627`).
- 6575: CONTRADICTS. It names `/agentharborfs/branches/{id}/diff|files`; the routes are
  `/branches/:id/diff|files` (6520–6521 has them right).
- 6417/6486–6488/7082: CONTRADICTS (editorial). The research-threads text and the summary example
  sit under the wrong headings.
- 6462: `depends_on: []` is omitted when empty.
- 6654: interior `.` components are accepted lexically (`validate_registered_context_file_path`
  rejects only `..`; `Path::components()` drops `.`). Not exploitable.

Manager Agent (7160–7574):

- 7504: MISSING. A confirmed verdict whose origin is a session is not relayed to its owning manager
  (verified: `voice_engine_calls.rs:284-285` logs "the hub does not deliver it to the session's
  owning manager yet"; no milestone item found).
- 7173–7177: `uptime` and `version` are absent from `ManagerStatusResponse`.

AREQ / Conversations (7575–8075):

- 8046, 7624: `Campaign.sessionIds` is always `[]`, and `AreqEntry.sessions` is empty whenever a
  milestone cites the AREQ (`ah-areq-ledger/src/ledger.rs:584-589`).
- 7648, 7659–7663, 7640: `approval.landing` never has `url`, `merged` or `failed`, and `approval`
  becomes `null` once the approve branch is gone (`ledger.rs:340, 545-580`).
- 7656: approve never records the approver's `<role>` (`handlers/areqs.rs:155-162`
  `operator_person`).
- 7725, 7867 vs 7700–7702 and Manager-Agent.md: CONTRADICTS. "`409` when not proposed", but
  agent-added cards are approvable and rejectable (`writes.rs:286,325,347`); the code follows
  Manager-Agent.md.
- 7725–7726: the approve `409` for an incompletely read workspace is not enforced (`decide` never
  reads `input.errors`); it is a leftover of number assignment.
- 7600–7601: a `proposal:<slug>` key is `400` on writes (`writes.rs:112-130` `parse_key`), not
  `404`.
- 7798–7815 vs 5696–5700: CONTRADICTS. The allowlist list omits the feedback create, withdraw,
  exploration and content routes that 5696 grants and `manager_consent.rs:855-900` allows.
- 8029: the active-branch `title` never names the repository (`active_branches.rs:180`).
- 7924–7925: a default title can be 81 characters (80 plus `…`).

SDK to Event Ingestion (8076–8779):

- 8615–8616: `fs-snapshots` has no default `limit` (50) and no default `branchable=true`
  (`sessions.rs:8017-8024`).
- 8275–8276: a non-regular file under the session file routes is `400`, not `404`, on two of three
  read paths (`agentharborfs_snapshots.rs:5695-5699`, `sessions.rs:10998-11001`).
- 8272–8273: an unchanged file carries `linesAdded: 0, linesRemoved: 0`.
- 8379: the prose names `taskId`/`workspacePath`, while `CreateSessionRequest` reads
  `task_id`/`workspace_path` (`types.rs:13696,13710`, verified), so camelCase keys are ignored
  silently. Not filed: API.md 2347 says this route "has no contract", and API.md itself spells it
  snake_case elsewhere (1317, 1565).
- 8764–8778: leader → server timeline ingestion has no producer (`SessionEvent::fleet_fence` and
  `fleet_host` have no non-test callers), and the existing variants serialize as
  `fleet_fence`/`fleet_host` with `kind`, not `fenceStarted` and so on. The `seq` part is an open
  item (above).
- 8080–8082: CONTRADICTS (with Task-Orchestration-SDK.md's table). The "allowlist" lists 9 routes
  and says all others are `403`; `sdk_auth.rs:933-975, 1033-1160` admits many more.
- 8207 vs 8362–8364: CONTRADICTS. Workspace tree browsing is "planned" at 8207 and "not exposed" at
  8362.
- 8415, 8423–8424: the timeline example's `kind`/`type` values are never emitted.

Capability Discovery to Delta (8780–9438):

- 9325–9362: Starting Points are served snake_case (`starting_points.rs:63-134`; the test
  `e2e_starting_points_rest.rs:304,322` pins it), while the spec documents camelCase.
- 9381, 9391: an unknown starting point is `404` (spec `400`); DELETE also answers an unspecified
  `409` when the starting point is in use.
- 8782, 8800: `GET /agents` is a hard-coded `codex`, `claude-code`, `openhands`
  (`capabilities.rs:55-72`). `openhands` does not parse as `AgentSoftware`, and most supported
  agents are missing.
- 8819, 8825–8826, 8820: `snapshotCapabilities` is always `[]`, `health` is always `healthy`,
  `overlay` is always absent, and there is no `controller`; registry hosts report `arch: x86_64`.
- 8952–8963: branches are served `isDefault`/`lastCommit`; the spec shows snake_case.
- 8997: the repository file list is buffered, not streamed (`services.rs:320-350`).
- 9109: an empty `subcommands` is omitted.
- 9141: workspace terms are not ordered by `relevanceScore` (`services.rs:690-702`).
- 9191: backtick completion lists the server's `$PATH`, not the executor's (`composer.rs:268`).
- 9192: composer `term` in session mode reads the repository record's checkout, not the session
  workspace.
- 9250–9251: composer 404s carry no `repository-not-found`/`session-not-found` code.
- 9426, 9434–9436: prepare/cleanup and delta bodies are snake_case; the spec names camelCase.

## Status-line corrections

- 5672–5676: `questions` (related options) is "approved … not built", but it is built
  (`RelatedOptions::resolve`, `feedback.rs:1199-1201`, commit a6685022b4, test
  `feedback_related_options.rs`).
- 6164–6169: the "built reasons" line should list `session_closed` as not built (it is never
  emitted).
- 6230 and 6293 (amendments of 2026-11-30 and 2026-12-02): built (`running_agent.rs:301-336`,
  `with_both_answer_spellings`).
- 6410: `pendingFeedback` is presented as live, but it is a stub (Unified-E2E open item).
- 6545: `X-AH-Idempotent` sits under "Implemented" but is not implemented.
- 6500: the deprecated task diff has no removal date in the spec; the code sends
  `Sunset: Thu, 31 Dec 2026 23:59:59 GMT`.
- 7198–7201, 7204: `manager_agent_invalid` for an unreadable `[manager]` and
  `manager_session_unavailable` are marked ☐ but are implemented
  (`evaluation_scheduler.rs:2280-2318`).
- 7509–7511: the ☐ shapes of `GET /voice/call-records`, `POST /manager/urgent-calls/{callId}/mark`
  and `GET /manager/urgent-calls` are implemented (`voice_rings.rs:583-686`).
- 7710: the in-place card edit ☐ is done (`writes.rs` `Decision::Edit` → `reword_card`).
- 7752, 7808: "not tenant-scoped until FM25" points at a completed milestone that does not
  tenant-scope the ledger.
- 7966: "`currentSessionId` is not filled yet" is stale (`summary()` fills it).
- 7985–7987: the sticky-session ☐ is built (commit 51b7a82ed6, FM14).
- 7890: `feedbackRequests` is "0 until forks link to the inbox", but `get_conversation` already
  counts them.
- 8207: see the contradiction with 8362.
- 9259: composer contract types are "to add", but they exist
  (`ah-rest-api-contract/src/composer_autocomplete.rs`).
- `milestones/Multi-OS-Testing.status.md` M12.3 claims the `os, status, tag` filters and "response
  schema matches specification" (see issue #8). M13.3 marks `fenceStarted` ✅, but only fixtures
  produce it. These are out of scope as documents and are listed for their owner.

## Unspecified behaviour noticed

Security-relevant first:

- Voice notes are org-scoped, not user-scoped, for list, audio and delete
  (`handlers/voice_notes.rs:280-332`). Any org member can read or delete another member's notes.
- A thinking-assistant intervention trusts `consentGranted` from the request body, and an
  assistant without `taskId` may pause any task of the tenant (`manager_thinking.rs:582-610,
  660-685`).
- No channel route checks a role: any member can create, patch, delete or test channels.
- The AREQ ledger is hub-wide. On a multi-tenant hub, any org's owner or operator passes
  `require_operator` (`handlers/areqs.rs:119-136`), and any member reads `/areqs` and
  `/active-branches`. Conversation routes have no role check.
- fleet-availability, check and summary apply no `org.view` entitlement, unlike `GET /executors`
  (`executors.rs:481, 532, 620`).
- The branch-maintenance `status`, `refresh` and `webhook` routes take no tenant or role
  (`starting_points.rs:1087-1150`).
- The composer `workspace_id` is never validated, and it falls back to the org's newest session
  (`composer.rs:519-533`). Prompt history treats a principal with no `user_id` as "every session"
  (`composer.rs:608-611`).
- The media socket's `?surface=` is client-supplied and not bound to the credential.

Other:

- `GET /manager/status` installs the tenant's Manager as a side effect.
- `POST /manager/notifications` and SDK-only routes without an `AhSdkToken` likely answer `500`
  (missing extension), not `401` or `403` (unconfirmed).
- A context-file PUT's precondition check and write are not atomic. GET serves raw bytes labelled
  `charset=utf-8`. `taskContextFiles` on a single-user hub's placed task is `501`.
- `parse_feature_catalog`: one malformed entry empties the whole catalog silently.
- `/feedback-deliveries` applies `LIMIT` before filtering to live deliveries.
- Feedback ids are numeric `i64`, while the examples use `fb-01HV…`.
- Semantic search: an empty or unknown `doc_types` gives zero results; `limit` has no maximum.
- `seek` ignores `mountReadonly`.

## Questions for the owner

1. Issue #8: which of 6987–7158 or 8818–8935 is canonical for each executor/fleet route?
2. Issue #9: is the Manager channel contract the spec's (`type`, `name`, `enabled`, `201`/`204`)
   or the code and CLI's (`channel_type`, `registered_at`, `200`)?
3. Issue #10: should withdraw follow the spec (idempotent `200`, `409`), or should the spec follow
   the pinned test (`400`)?
4. Several sections (Starting Points, delta, prepare/cleanup, Repository Branches,
   `POST /sessions`) are documented in one casing and served in the other. Which is authoritative
   for each?
5. Feedback expiry (#5): is the owner a server sweep that emits `feedback_expired`, or is `timeout`
   dropped in favour of `expiresAt`?
6. Is the AREQ ledger served to ordinary tenant users on a multi-tenant hub, and which milestone
   tenant-scopes it now that FM25 is closed?
7. Are voice notes private to their capturer on a multi-user hub?
8. Is leader → server timeline ingestion (8764) still intended over QUIC, or should the section be
   marked planned?

## Out-of-scope candidates

- **Security, `specs/Hosted-Tenant-Isolation.md` § "The server's own filesystem" (ah-top-4b):**
  `POST /api/v1/delta/apply` is mounted on hosted servers (`server.rs:3591`, the shared
  `api_routes`). `apply_delta_handler` (`handlers/delta.rs:135-200`) takes no principal, makes no
  multi-tenant check and does not call `refuse_server_filesystem`. Its only guard,
  `validate_workspace_path`, allows every path when no prefixes are configured (the default). A
  tenant can therefore apply a delta, writing files, into any git checkout on the hosted server.
  `/workspaces/prepare` and `/cleanup` are refused there. Verified by reading. API.md 9431 states
  only "inside the target environment", so no in-scope sentence is broken. Not filed here; the
  hosted-isolation owner should take it first.
- Same owner: in session mode, composer `at` completion scans the session's `mount_path` on the
  server (`composer.rs:116-131, 507-513`). For a hosted session that path is on the executor.
- `specs/Communication-Channels.md` § Channel Router (979–992): the urgency routing defaults
  touched by issue #6.
- `specs/Agent-Feedback.md`: repeats the timeout (1022–1024), Feedback Log (1410–1427),
  octet-stream (1395) and `respondedAt` (1276) statements (Agent-Feedback group).
- `specs/Manager-Agent.md` 998–999 vs 2954–2958 (`approved-by` with or without role).
- `specs/Multi-OS-Testing.md` 138–139: fleet shape spelling (partly recorded by ah-top-6a).
- `specs/Inbox-Prioritization.md` / `specs/Phone-PWA.md`: per-user voice notes.
- `specs/UI-Actions-On-Session-Files.md`: UIA-AREQ12 server side (Draft, unbuilt).
