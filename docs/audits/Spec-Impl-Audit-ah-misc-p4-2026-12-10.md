# Spec-vs-implementation audit: ah-misc part 4 (REST-Service/API.md, chunk 2 of 4), 2026-12-10

Cloud task `audit-ah-misc-p4`, part of the 2026-12-10 spec-versus-implementation audit.

- Scope: `specs/REST-Service/API.md`, from the heading `#### Close a Task` (line 3047) through the
  end of `#### LLM Traffic` (line 5601). That is about 181 KiB of spec text.
- Method: code reading with `rg`, `git log` and `git blame`. Nothing was built or run.
- Process: six Claude Opus 5.5 sub-agents, at high effort, read one section range each. I
  checked every filed finding against the code myself before filing it, and de-duplicated the
  findings.

Classifications:

- **IMPLEMENTED**: the code does what the statement says.
- **DIFFERS**: the code does something the statement contradicts.
- **MISSING**: the statement is specified and not implemented.
- **UNSPECIFIED**: behaviour that matters but that no spec states. Recorded here only.
- **CONTRADICTS**: the spec contradicts itself or another spec.

## SHAs read

| Repository | Ref | SHA | Use |
|---|---|---|---|
| agent-harbor | `origin/agents` at start | `e6e2e741a2737f44754b779569f06912d4ad78c5` | spec text and product code (all citations `@e6e2e741a2`) |
| agent-harbor | `origin/agents` at the de-dup re-check | `644311274d6c106cc8c88139648c532a0325a203` | `issues/` searched again before filing |
| agent-harbor/platform | submodule at `origin/agents` (`git ls-tree origin/agents platform`) | `863cec96bb20846a939436a0b5968305581435d1` | hosted platform |
| agent-harbor/platform | its own `agents` tip | `10a869de5d13a220d8a85b9eb43a7bb81474e28d` (59 commits newer) | hosted platform |

The hosted platform serves none of the routes in this range. A search of both platform trees
for the inbox, cursor, proposal, capability-policy, viewing, prompt, delivery-operation,
recording, direct-session, search and llm-traffic routes found nothing. On a hosted deployment
these routes are served by `ah-rest-server` in multi-tenant mode, so the multi-tenant statements
were checked there.

The fleet audit branches searched for de-duplication were `origin/audit/ah-top-4b-1210` and
`origin/audit/ah-top-6a-1210`.

## Totals

| Statements checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS | Issues filed |
|---|---|---|---|---|---|---|
| 360 | 311 | 28 | 10 | 27 | 6 | 12 |

The range was read in full. Some statements were checked by symbol and status code rather than
traced end to end. Each is listed under "Partly traced" in its section.

## Per section

### Lines 3047-3385: Close a Task, Cache Warmth, Inbox

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 53 | 47 | 3 | 2 | 4 | 1 |

- **Filed, DIFFERS**: an unknown or missing close status answers `422`, not `400`
  (API.md:3061).
  Issue: `issues/2026-12-10-closing-a-task-with-an-unknown-status-answers-422-not-400.org`.
- **Recorded elsewhere, DIFFERS**: `call_verdict` never carries `session` (API.md:3251).
  Record: `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org:270`, the operator's
  shortcut of 2026-12-07, still `[ ]`.
- **Recorded elsewhere, MISSING**: an item the Manager owns is still listed (API.md:3321).
  Record: `issues/2026-12-06-a-manager-sends-reframes-itself-and-has-every-feedback-route.org`,
  § Ownership.
- **Recorded elsewhere, MISSING**: a note never leaves by being reviewed, because no review
  route exists (API.md:3270). Record:
  `milestones/2026-11-27-Voice-Calls-In-Product.milestones.org:495`, `[ ]`.
- **Over the cap, DIFFERS**: `session.label` is handle-first, `host:name · Title`, for a session
  with a handle (API.md:3283-3287). Code: `InboxSessionSummary::label`,
  `crates/ah-rest-api-contract/src/types.rs:4099@e6e2e741a2`. The code follows Session-Handles
  SH-AREQ6. Owner question below.
- **Over the cap, CONTRADICTS**: "the response never waits for a session's history to be read"
  (API.md:3362-3364) is unqualified. Session-Activity-States.md:1192-1194 and :1286-1290 say a
  multi-tenant server reads each session's wait from its history. The code follows the latter:
  `waiting_sessions_from_history`, `crates/ah-rest-server/src/inbox.rs:2459@e6e2e741a2`.
- **Partly traced**:
  - the request-specificity fold (3305-3310);
  - an `interactive_command` item leaving on pause or resume;
  - the source of `lastMessage`;
  - how clients render `label`.

### Lines 3386-3818: Claim an inbox item, Stop the Manager's activity, Deliver a Manager decision, The inbox stream

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 60 | 55 | 3 | 1 | 5 | 1 |

- **Filed, DIFFERS, security**: a person's UI credential is not refused on a claim, renewal or
  release under an `evaluation-scheduler:` claimant (API.md:3495-3502).
  Issue: `issues/2026-12-10-a-webui-credential-can-claim-an-inbox-item-as-the-evaluation-scheduler.org`.
- **Filed, DIFFERS**: a stopped item's operator hold reports a moving `expiresAt`, so every
  stream read sends a `claims` change (API.md:3811-3812).
  Issue: `issues/2026-12-10-a-stopped-inbox-item-reports-a-claim-change-on-every-inbox-stream-read.org`.
- **Recorded elsewhere, MISSING**: the evaluation scheduler still polls its fleet servers'
  inboxes every 15 s (`FLEET_INBOX_POLL`). Record:
  `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org:452`, `[ ]`. The same item
  covers a Manager-token claim reading the whole inbox (API.md:3591).
- **Recorded elsewhere**: there is no WebUI or TUI stop button. Record:
  `issues/2026-11-28-the-inbox-views-show-no-manager-composing-badge-and-no-stop-button.org`.
- **Over the cap, DIFFERS**: on a server with REST authentication, the stop route refuses a
  valid `AhUiToken` with `401`, but the spec says "A person's UI credential (`AhUiToken`, the
  WebUI's cookie) is admitted" (API.md:3619-3621). Code:
  `crates/ah-rest-server/src/middleware/tenant.rs:917-944@e6e2e741a2`. The covering test runs
  only without REST auth. Sub-agent finding; I did not re-verify it. Owner question below.
- **Over the cap, CONTRADICTS**: the decision route's plain `409` is said to be
  `{"code": "conflict"}` (API.md:3677-3679, 3690). § API Conventions (API.md:836-846) and the
  code (`ServerError::Conflict` → Problem+JSON, `crates/ah-rest-server/src/error.rs:638`) have
  no `code` member.
- **Partly traced**:
  - the item id's origin timestamp on upload (3476-3481);
  - the scheduler's internal cancellation;
  - the stop relay's error mapping.

### Lines 3819-4300: Inbox cursors, Viewing heartbeat, Proposals, Capability policy

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 66 | 62 | 0 | 1 | 7 | 2 |

The checked count includes one deferred statement. Separately, 14 statements marked ☐ proposed
were compared with the code for the status-line corrections only.

- **Filed, MISSING**: FES-AREQ11, the WebUI half. The WebUI walks the inbox with a per-tab
  client-side navigator and never moves the server's `default` cursor (API.md:3846-3852).
  Issue: `issues/2026-12-10-the-webuis-inbox-next-and-prev-never-use-the-servers-default-cursor.org`.
  The CLI and TUI halves are planned and not done:
  `milestones/2026-10-14-Inbox-Prioritization.milestones.org:1706-1718` (M17).
- **Deferred, not counted as a gap**: the server capability `capability-policy.effects` is not
  advertised. Its requirement HCC-AREQ2 is "☐ Not met" (API.md:11414).
- **Recorded elsewhere, ☐ text**: "Who may read" a proposal (any caller in the tenant reads
  every proposal). Record:
  `issues/2026-11-30-any-caller-of-the-tenant-reads-every-connector-proposal-and-its-receipt-not-only-the-bound-session-and-its-deciders.org`.
- **Recorded elsewhere, ☐ text**: proposal `target` at send time. Record:
  `issues/2026-11-30-an-approved-connector-proposal-runs-against-whatever-target-is-configured-at-send-time-not-the-one-its-approver-saw.org`.
- **Over the cap, CONTRADICTS**: "An approval whose tool has no registered action is `422` and
  claims nothing" (API.md:4169-4170). The approved M7e text
  (Department-SaaS-Connectors.md:3410-3412) and the code (`execution_target`,
  `crates/ah-rest-server/src/handlers/proposals.rs:1421-1440@e6e2e741a2`) fall back to the
  connector's stdio server. Only a tool with neither target is `422`. Wording sync.
- **Over the cap, CONTRADICTS**: "A second approval ... of a decided proposal is `409`"
  (API.md:4170-4171). The same section's table (4093), Department-SaaS-Connectors.md:3428-3431
  and the code (`proposals.rs:2062-2085`) treat it as a retry of an unfinished effect. Wording
  sync.
- **Partly traced**:
  - the branches of `proposal::authorize_decision`;
  - `validate_policy_write`;
  - `judge_step`;
  - the TUI's and CLI's heartbeat cadence;
  - the Electron GUI's token injection, checked at its allowlist module only.

### Lines 4301-4582: Send Prompt to Existing Session, Read One Delivery

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 59 | 53 | 6 | 0 | 7 | 0 |

- **Filed, DIFFERS**: a prompt to a fleet session through the daemon is re-typed. Success
  becomes `200` with unknown fields dropped, and a refusal is reshaped, losing `Retry-After`
  (API.md:4413-4419).
  Issue: `issues/2026-12-10-a-prompt-to-a-fleet-session-does-not-relay-the-servers-status-and-body.org`.
- **Over the cap, DIFFERS**: "A share **drive** token resolves to a `collaborator`; a
  **suggest** token is rejected here and routed to `POST /api/v1/sessions/{id}/suggestions`"
  (API.md:4425). The prompt route never reads a share token. Drive tokens are honoured only on
  the unspecified `POST /api/v1/shared/{id}/join` and `/drive` (`sharing.rs:993`, `:1080`).
  Multi-Participant-Sessions.md:333-336 has the same text. Sub-agent finding; not re-verified.
- **Over the cap, DIFFERS**: "Rate limited per tenant/project (same bucket as `session/prompt`
  over ACP)" (API.md:4420). REST uses the generic `tenant:`/`ip:` window
  (`middleware/rate_limit.rs:401`). ACP limits only concurrent connections. There is no project
  bucket.
- **Over the cap, DIFFERS**: "bodies are capped at 16 KiB" (API.md:4420). The only limit is
  16,000 characters, including the session's context (`MAX_CONTEXT_CHARS`, `sessions.rs:88`),
  answered as `200 accepted:false, stopReason:"context_limit"`. The contract's
  `#[validate(length(max = 16_000))]` is never called.
- **Over the cap, DIFFERS**: the `deliveryState` list (API.md:4449-4450) omits `in_flight` and
  `acknowledged`, which the code returns (`SessionDeliveryState::as_str`,
  `crates/ah-local-db/src/session_delivery_operations.rs:69-78`). API.md:4451 itself relies on
  `acknowledged`.
- **Over the cap, DIFFERS**: "`4xx` Problem+JSON on validation/auth errors" (API.md:4497). A
  malformed or incomplete body gets axum's plain-text `422`. This is the same cross-cutting
  cause as the close-task issue.
- **Partly traced**:
  - `structured_prompt_unavailable` on an enrolled executor (4411);
  - ACP transport parity (4505);
  - journal recovery of a stopped daemon (4486-4492).

### Lines 4583-5037: Logs and Events, Session Lifecycle Feed

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 56 | 39 | 10 | 3 | 2 | 2 |

- **Filed, MISSING**: the `/events` history filters `type`, `level`, `since`, `until`, `page`,
  `perPage` and `sort` (API.md:4615-4616, 4964-4971). This covers 3 statements and needs an
  owner decision.
  Issue: `issues/2026-12-10-the-session-events-route-has-none-of-the-history-filters-the-spec-lists.org`.
- **Filed, DIFFERS**: a diff's head and tail are cut by line count only, not clamped to 64 KiB
  (API.md:4791).
  Issue: `issues/2026-12-10-a-truncated-diff-events-head-and-tail-are-not-clamped-to-64-kib.org`.
- **Filed, DIFFERS**: `fullDiffUrl` names the absolute workspace path, so it answers `404`
  (API.md:4794).
  Issue: `issues/2026-12-10-a-diff-events-full-diff-url-names-the-absolute-workspace-path-and-answers-404.org`.
- **Filed, DIFFERS**: every non-shell `tool_result` carries `exit_code: 4294967295`
  (API.md:4663).
  Issue: `issues/2026-12-10-every-non-shell-tool-result-event-carries-exit-code-4294967295.org`.
- **Filed, DIFFERS**: the examples do not match the wire: `ts`, `mountPath`/`workingCopyMode`,
  top-level token counts, snake_case `usage`, `null` `tool_execution_id`, omitted `truncated`
  (API.md:4626ff, 4717-4769, 4795, 4797, 4808, 4827). This covers 6 statements and needs an
  owner decision.
  Issue: `issues/2026-12-10-the-session-event-examples-do-not-match-the-served-wire.org`.
- **Over the cap, DIFFERS**: the lifecycle `resync` text lists a cursor "from before a server
  restart" as unreplayable (API.md:4980). The journal and epoch now survive restarts
  (`crates/ah-rest-server/src/session_lifecycle_persist.rs:1-25`). Remote-Mode.md:200 has the
  same stale wording.
- **Over the cap, CONTRADICTS**: "Every `session` frame carries an `id`" (API.md:4588) against
  the id-less usage frames (API.md:4865) and prevented-halts frames (API.md:224). The code has
  `Frame::Derived` (`topic_event_stream.rs:612`).
- **Over the cap, CONTRADICTS**: "`diff` events are emitted automatically whenever the
  passthrough recorder detects a completed file write" (API.md:4711) against
  FS-Snapshots-Overview.md:277, "Continuous snapshots are opt-in". The code follows the opt-in
  rule (`auto_snapshot.rs:428`).
- **Partly traced**:
  - `EventId` `<seq>.<sub>` numbering;
  - the internals of the `proxy_usage` gap and unbind;
  - "exactly one `command_returned`";
  - team scoping on `/logs`, `/participants` and `/events`.

### Lines 5038-5601: Session Recording Upstream, upgrades/agents, Paginated Event History, Conversation Export, LLM Traffic

| Checked | Implemented | DIFFERS | MISSING | UNSPECIFIED | CONTRADICTS |
|---|---|---|---|---|---|
| 66 | 55 | 6 | 3 | 2 | 0 |

- **Filed, DIFFERS**: the recording append and finalize bodies are snake_case on the wire, but
  the spec documents `acknowledgedSeq`, `finalEventSeq` and `finalizedAt` (API.md:5081, 5095,
  5101). This covers 2 statements and needs an owner decision.
  Issue: `issues/2026-12-10-the-recording-append-and-finalize-bodies-are-snake-case-but-the-spec-documents-camel-case.org`.
- **Filed, DIFFERS**: the LLM-traffic stream sends after `end`, can send `end` twice, and stays
  open (API.md:5587).
  Issue: `issues/2026-12-10-the-llm-traffic-stream-keeps-sending-after-its-end-event.org`.
- **Recorded elsewhere, MISSING**: `authMode` in the `PUT /direct` registration (API.md:5141).
  Record:
  `issues/2026-11-05-the-hub-cannot-identify-a-direct-sessions-warmth-surface-because-registrations-carry-no-auth-mode.org`.
- **Recorded elsewhere, MISSING**: search `index_pending` (API.md:5306, 5311). Record:
  `issues/2026-12-05-the-session-index-backlog-drains-only-when-a-search-arrives-and-a-search-does-not-say-it-is-incomplete.org`.
- **Recorded elsewhere, MISSING**: `POST /api/v1/upgrades/agents` has no route (API.md:5404-5486).
  Record: `milestones/Live-Upgrades.milestones.org:1540-1547` and `:1762-1771`, LU-M7
  `in_progress`, where the REST handler is "still to write".
- **Over the cap, DIFFERS**: finalize "writes an `events.finalized` sidecar" (API.md:5090). It
  now marks a `recordings_index` row, and its comment says the sidecar "is **no longer
  written**" (`crates/ah-rest-server/src/handlers/recording.rs:1208-1213@e6e2e741a2`). I
  verified this one. It is also noted in the casing issue.
- **Over the cap, DIFFERS**: `X-AH-Last-Event-Seq` is listed under "Required request headers"
  (API.md:5069-5070). The server parses it as optional (`parse_optional_u64_header`,
  `recording.rs:1461`). I verified this one. Owner question: make the spec say optional, or
  refuse the append.
- **Over the cap, DIFFERS**: the conversation export's thinking heading is
  `## Agent (thinking) (external agent text)`, indented, not `## Agent (thinking)`
  (API.md:5553). This is deliberate hardening (`external_markdown_section`,
  `crates/ah-rest-server/src/conversation_export.rs:23-31`). I verified this one. The spec
  should follow the code.
- **Partly traced**:
  - the session-import action state machine;
  - continuations register;
  - `native-sessions/resume`;
  - handle-claim edge cases (SH-AREQ5);
  - the persistence of `sessionDeleted`;
  - the SDS5 audit-chain `503`;
  - whether the QUIC ingest reaches the same handler path as HTTPS.

## Status-line corrections (for the spec owner; not filed)

1. API.md:3087: the list omitting `cacheWarmth` while history is read is tagged
   `[status:proposed]`, but it is built (`attach_held`, `sessions.rs:5611-5619`;
   `cache_warmth.rs`).
2. API.md:3170: the security_approval, areq_approval and interactive_command kinds are marked
   "☐ Proposed", but all three are built and tested (`tests/inbox_security_approval.rs`,
   `tests/inbox_gate_events.rs`, `tests/inbox_areq_approval.rs`).
3. API.md:3221: "ICH1 D3, not built" is stale. The fallback routing is built
   (`crates/ah-background-proc/src/handover.rs:56`). Separately,
   `milestones/2026-12-04-Interactive-Command-Handover.milestones.org` still lists ICH1 as
   `planned` with every D unchecked.
4. API.md:3823-3827: § Inbox cursors says "☐ proposed ... Being implemented on branch `fes-m13`
   ...; not landed".
   - FES-M13 is `completed` and landed 2026-12-03, and its spec changes were approved
     2026-12-04 (`milestones/2026-11-03-Front-End-Surfaces.milestones.org:460-467`, `504`).
   - The ☐ marks at 3876, 3889, 3899, 3900, 3908, 3912, 3919, 3920, 3932, 3942 and 3946 describe
     built behaviour.
   - § Fast Next and Prev (3953) is fully built (`ahead` and the `landedOn` reconcile); whether
     it is approved is an owner question.
5. API.md:4191-4243: the Proposals Capabilities text says "mostly not built". Built:
   - `level`, `memberOf` and `members`;
   - set entries' `exclude`, `admitted` and `notAdmitted`;
   - tool-capability denial checks.

   Not built: the Proposal wire fields (`capability`, ...), unattended settlement, the
   `?capability`/`?context`/`?settled_by` filters, and `POST /sessions/{id}/connector-calls`.
6. API.md:4508-4530: the "_Proposed amendment 2026-12-02_" (a follow-up prompt to a session
   whose turn ended) is built (`FINISHED_LAUNCH_SWEEP_WAIT`, `executor.rs:167`;
   `resume_unsupported`). The `stopReason` list at 4470-4474 should then include
   `resume_unsupported`.
7. API.md:4557 and 4563: Read One Delivery's `promptStatus` and `retrievedBy`, both "proposed
   amendment, 2026-12-08", are built (`types.rs:3204`, `3215`; `sessions.rs:12697-12731`). One
   gap inside that proposal: `promptStatus` is returned for rejected operations too, unlike the
   prompt response.
8. API.md:4997 and 5007: the FES-M2 amendments ("proposed ... awaiting approval") are built:
   - `originFrontEnd` on create requests;
   - host and display fields;
   - fleet sessions on the daemon feed;
   - the 5 s lookup fallback.

   Also, `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org:453` ("journal epoch and
   cursor persisted") is `[ ]` but built (`session_lifecycle_persist.rs`).
9. API.md:5173, 5179 and 5186: `viewerIntent` ("☐ Proposed, M9h") and `standingDigest`
   ("☐ Proposed (ANC-AREQ3)") are built on both ends (`daemon_channel.rs:1153`, `1339`;
   `crates/ah-server/src/direct_upstream.rs:3639`, `3689`).
10. API.md:5404-5486: `POST /api/v1/upgrades/agents` reads as approved and normative, with no
    note that it is unbuilt (LU-M7 `in_progress`).

## Unspecified behaviour noticed (ledger only)

- **Close a Task**:
  - closing a task whose raw status is unknown (`stopped`, `merged`) echoes `pending`
    (`task_status_from_record`); no writer of those values was found;
  - `close_task` reads and then updates without `compare_and_set_status`, so it can race with a
    finalizer.
- **Inbox**:
  - side items never carry `cacheWarmth`;
  - `call_verdict` items are listed to every caller in the organization, not per user;
  - `verdict:<callId>` omits `/1` for `n = 1`.
- **Claims and decisions**:
  - a delivery reusing a delivered `operationId` under another claimant gets
    `409 no_longer_waiting`;
  - `item_waits` reads the whole inbox for a parked gate or an AREQ proposal;
  - at most 4096 stopped-item holds and 4096 delivered decisions are kept;
  - a DELETE of an item the hub does not list answers `204` without relaying;
  - a relayed stop cancels the hub's evaluations even when the origin answered `503`;
  - `changed` frames carry the reason `cursor`.
- **Inbox cursors, viewing, proposals, capability policy**:
  - a cursor move retries its compare-and-swap 8 times, then answers `500`;
  - `POST /proposals` gives `404` for an unknown connector and `400` for a malformed Extension
    name;
  - a missing `session_id`, `extension` or `tool` gets axum's `422`;
  - an id collision answers `409`;
  - `GET /api/v1/capabilities` refuses agent credentials;
  - `PUT /viewing` answers `204` with no evaluation configured;
  - `policy_revision` is added to proposal answers.
- **Prompts and deliveries**:
  - `POST /api/v1/shared/{id}/join` and `/drive` exist but no spec names them;
  - `from.kind` also accepts `system`, `guest`, `channel_participant` and `peer_agent`, and
    `from.display_name` is accepted;
  - `prompt-status` answers `404` for a non-direct session, and its origin check rests on the
    self-asserted `X-AH-Device-Id` (safe only because the route is single-user);
  - kept relayed answers are capped at 4096;
  - the `prompt_delivery` SSE filter is per session id only (safe only because direct sessions
    are single-user);
  - the `429` code `session_message_bound` is not named in the spec.
- **Logs, events, lifecycle**:
  - `/logs` of a direct session is relayed from its origin, with `503 origin_unreachable`;
  - `/events` also carries `pty`, `cache_warmth` and prompt-delivery frames;
  - the auto-snapshot `diff` event never carries `tool_execution_id`.
- **Recording, direct sessions, history**:
  - finalize answers `409` for a different or premature `final_event_seq`;
  - the legacy JSON append answers `400` when the header and body seq differ, and accepts
    `frames` as a number array;
  - a direct registration stores `queued` and `provisioning` as `running`;
  - an `events/history` page can differ from `limit` when events share a millisecond;
  - an archived-session launch is refused when its source ran under a tool allow-list.

## Questions for the owner

1. Recording casing: make the spec snake_case (as the wire and every client are), or make the
   contract camelCase with aliases? Issue filed.
2. `/events` filters: build them, or drop API.md:4615-4616 and 4964-4971 in favour of
   `/events/history` and `?kinds=`? Issue filed.
3. Event examples: is the wire canonical, so the examples in § Logs and Events and near
   API.md:11999 should be fixed? Issue filed.
4. Which plan owns the WebUI half of FES-AREQ11: Inbox-Prioritization M17, FES, or a WebUI
   milestone?
5. Should a GUI token count as "the user's" on the routes that answer an item when REST
   authentication is on (the stop route, the user's-send routes)? Or should API.md:3619-3621 be
   qualified?
6. Should API.md § Inbox document `session.handle` and the handle-first `session.label`?
7. Is § Fast Next and Prev approved?
8. `X-AH-Last-Event-Seq`: optional in the spec, or refused when absent?
9. API.md:4349 says a non-asserting credential "is taken as the person it names, whatever its
   body ... says", but 4368 and 4425 (and the code) refuse a forbidden `from` with `403`. Which
   one holds?
10. API.md:4322, "A paused session is resumed, not rejected": should it exclude a budget pause
    whose cap still blocks (Spend-Circuit-Breakers.md)?
11. API.md:5135 ("a re-registration replaces the stored one") against 5139 and 5141 (a missing
    version, model or authMode is kept): should 5135 say "except version, model and authMode"?
12. `issues/2026-11-25-an-agentic-campaign-managers-session-token-is-refused-on-the-inbox-claim-route.org`
    is still `open`, but the spec now refuses session tokens on the claim route, and the
    Manager-token path landed (`issues/2026-12-06-…`, fixed). Close it as superseded? (Not
    edited here.)

## Extra gaps over the caps (not filed)

The 12-issue cap was reached. These remaining gaps were found and not filed. Gaps marked
"verified" were re-checked against the code by me; the others are sub-agent findings.

| # | Class | Spec | Code | Note |
|---|---|---|---|---|
| 1 | DIFFERS | API.md:3283-3287 `session.label` | `types.rs:4099` `InboxSessionSummary::label` | owner question 6 |
| 2 | CONTRADICTS | API.md:3362-3364 vs Session-Activity-States.md:1192, 1286 | `inbox.rs:2459` | wording |
| 3 | DIFFERS | API.md:3619-3621 `AhUiToken` admitted on stop | `middleware/tenant.rs:917-944` | owner question 5 |
| 4 | CONTRADICTS | API.md:3677-3679 `{"code":"conflict"}` vs API.md:836-846 | `error.rs:638` | wording |
| 5 | CONTRADICTS | API.md:4169-4170 vs Department-SaaS-Connectors.md:3410-3412 | `proposals.rs:1421-1440` | wording |
| 6 | CONTRADICTS | API.md:4170-4171 vs API.md:4093, Department-SaaS-Connectors.md:3428-3431 | `proposals.rs:2062-2085` | wording |
| 7 | DIFFERS | API.md:4425 share drive and suggest tokens | `sharing.rs:993`, `1080`; `sessions.rs:12098` | also Multi-Participant-Sessions.md:333 |
| 8 | DIFFERS | API.md:4420 shared ACP bucket, per project | `middleware/rate_limit.rs:401` | likely drop the sentence |
| 9 | DIFFERS | API.md:4420 16 KiB body cap | `sessions.rs:88` `MAX_CONTEXT_CHARS` | characters plus context, not bytes |
| 10 | DIFFERS | API.md:4449-4450 `deliveryState` list | `session_delivery_operations.rs:69-78` | add `in_flight`, `acknowledged` |
| 11 | DIFFERS | API.md:4497 Problem+JSON 4xx | axum `JsonRejection` (plain-text `422`) | cross-cutting; same cause as the close-task issue |
| 12 | CONTRADICTS | API.md:4588 every `session` frame has an `id` vs API.md:224, 4865 | `topic_event_stream.rs:612` | wording |
| 13 | CONTRADICTS | API.md:4711 diff on every write vs FS-Snapshots-Overview.md:277 | `auto_snapshot.rs:428` | wording |
| 14 | DIFFERS | API.md:4980 resync after restart | `session_lifecycle_persist.rs:1-25` | also Remote-Mode.md:200 |
| 15 | DIFFERS | API.md:5090 `events.finalized` sidecar | `recording.rs:1208-1213` | verified |
| 16 | DIFFERS | API.md:5069-5070 `X-AH-Last-Event-Seq` required | `recording.rs:1461` | verified; owner question 8 |
| 17 | DIFFERS | API.md:5553 `## Agent (thinking)` | `conversation_export.rs:23-31` | verified; hardening |

## Out-of-scope candidates

| Statement | Owning group |
|---|---|
| specs/Command-Execution-Tracing.md:219 relies on `…/events?type=tool_result` (see the `/events` filters issue) | top-level specs (ah-top) |
| specs/Remote-Mode.md:200, "a server restart" forces a list; stale beside Remote-Mode.md:222 | top-level specs (ah-top) |
| specs/Multi-Participant-Sessions.md:333-336, the share-token text (gap 7) | top-level specs (ah-top) |
| specs/Inbox-Prioritization.md:964-968, the WebUI Next on the `default` cursor | top-level specs (ah-top); WebUI owners |
| specs/Session-Activity-States.md:1192, 1286, the counterpart of gap 2 | top-level specs (ah-top) |
| specs/FS-Snapshots/FS-Snapshots-Overview.md:277, the counterpart of gap 13 | ah-misc (FS-Snapshots part) |
| API.md:11999, SSE taxonomy with the same `ts`/`mountPath` drift | REST-Service/API.md chunk 4 |
| API.md:7483-7485, the note distil and proposals routes (absent) | REST-Service/API.md chunk 3 (Voice/notes) |
| Manager-Agent.md FM-AREQ55, the scheduler skipping owned items | top-level specs (ah-top) |
| The QUIC recording push ingest (Executor-Enrollment) | top-level specs (ah-top); Self-Hosted-Fleet |
