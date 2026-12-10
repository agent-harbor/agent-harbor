# Spec-vs-implementation audit: ah-misc part 6 (2026-12-10)

Cloud task `audit-ah-misc-p6`, group `ah-misc`, part 6 of 7. The audit read
code and ran nothing: no builds, no tests. Six sub-agents audited one section
each. Every finding below that is filed as an issue was checked again
against the code by the session before it was filed.

## Scope

- `specs/REST-Service/API.md`, lines 9439–12056: from `#### Draft Task
  Management` through the `## Planned Changes: Workflow Operations,
  Revisions, and Triggers` section (chunk 4 of 4).
- `specs/REST-Service/Direct-Sandbox-Launch.md`, the whole document
  (lines 1–1018).

## SHAs read

| Repository | Ref | SHA |
| --- | --- | --- |
| agent-harbor (specs and code) | `origin/agents` at start | `e6e2e741a2737f44754b779569f06912d4ad78c5` |
| agent-harbor (re-check before push) | `origin/agents` | `3f2dea326cbfd3d554757886b72cf00d32616b91` |
| platform | submodule pin at `e6e2e741a` | `863cec96bb20846a939436a0b5968305581435d1` |
| platform | `agents` tip (newer) | `10a869de5d13a220d8a85b9eb43a7bb81474e28d` |

Before the push, the session re-checked `origin/agents` at `3f2dea326`.
Between `e6e2e741a` and `3f2dea326` nothing changed in the cited specs or
code files. The three issues added upstream in that window cover other
areas.

Every citation is `path:line@e6e2e741a` unless it says otherwise. The
platform tree was searched for the hosted parts:

- the LLM proxy, account limits, plan worth, telemetry ingest and inbound
  email do not appear in it at either SHA;
- `/api/v1/catalog/extras` sits at
  `crates/ah-platform-api/src/lib.rs:641` at both SHAs;
- `tray_metrics` is never configured.

## Results per section

The rows count statements or tight groups of statements. A row can carry
two classes, for example DIFFERS and CONTRADICTS, so the classes overlap.
"Filed" names the issue file. Each issue is
`issues/2026-12-10-<slug>.org`, and only its slug is shown.

### API.md 9439–10186: Draft Task Management, Followers and Multi-OS Execution, Onboarding Workflow, Extensions

About 70 statements checked:

| Class | Count |
| --- | --- |
| Implemented | 47 |
| DIFFERS | 12 (1 already recorded) |
| MISSING | 4 |
| CONTRADICTS | 3 |
| UNSPECIFIED | 7 |

Also excluded from the counts:

- 2 statements are not gaps because M12 is still open
  (`milestones/REST-Service/REST-Service.status.md:622-638`): `/projects`,
  and the `/repos` parameters and `lastUsedAt`.
- 1 statement is not classified: the connector catalog at 9857–9946 is
  marked agent-proposed and pending approval. It was only spot-checked.

Filed:

- `rest-extension-publish-checks-publication-approve-against-a-requester-named-in-the-request-body`
  (DIFFERS, security, medium).
- `the-rust-rest-client-lists-repositories-at-api-v1-repositories-which-the-server-does-not-serve`
  (DIFFERS, medium).
- `the-rest-spec-documents-the-onboarding-wire-in-camelcase-but-the-server-and-user-onboarding-spec-use-snake-case`
  (DIFFERS and CONTRADICTS, owner decision).
- `get-extensions-name-returns-no-options-schema-and-the-put-extensions-name-options-route-does-not-exist`
  (DIFFERS and MISSING).
- `the-extension-scope-token-is-tenant-in-the-rest-spec-and-the-listing-but-the-scope-parameter-accepts-only-org`
  (DIFFERS and CONTRADICTS).

Already recorded:

- 9443–9445, draft ownership by a team or a personal profile:
  `issues/2026-12-05-a-resource-with-no-team-is-listed-to-every-team-instead-of-belonging-to-a-team-or-a-personal-profile.org`.

Over the cap (not filed; see "Extra gaps over the caps"): A-1 through A-7.

### API.md 10187–10629: Sandbox Profiles, Execution Profiles, Marketplace, Config Reload, Prevented-Halt Leaf Names, OpenTelemetry Export Health, Session Telemetry Ingest, Inbound Email

About 70 statements checked:

| Class | Count |
| --- | --- |
| Implemented | ~58 |
| DIFFERS | 9 |
| MISSING | 0 |
| CONTRADICTS | 1 |
| UNSPECIFIED | 9 |

Sandbox Profiles (10187–10264) is marked ☐ Planned (SBP-M8, open in
`milestones/2026-09-29-Sandbox-Profiles.milestones.org:988`). No routes
exist, which matches its status. It was not counted as a gap.

Filed:

- `the-marketplace-browse-route-reads-any-server-directory-a-caller-names-and-never-the-configured-registry`
  (DIFFERS, security, medium).
- `config-reload-scans-ah-extras-marketplace-not-the-specified-ah-extensions-marketplace-and-nothing-writes-the-offered-set`
  (DIFFERS, owner decision).

Already recorded (temporary by design, so not gaps):

- the `/marketplace/extras` alias:
  `issues/2026-11-28-drop-the-marketplace-extras-alias-once-the-website-calls-the-extensions-route.org`;
- the `/catalog/extras` route:
  `issues/2026-11-28-rename-the-platform-catalog-extras-route-once-its-clients-move.org`.

Over the cap: B-1 through B-7.

### API.md 10630–11188: Remote LLM Proxy, Account Limits, Plan worth

73 statements checked:

| Class | Count |
| --- | --- |
| Implemented | 66 |
| DIFFERS | 7 |
| MISSING | 0 |
| CONTRADICTS | 3 |
| UNSPECIFIED | 9 |

All of these routes are in agent-harbor. They are mounted only when
`hosted_cell` is `None` (`crates/ah-rest-server/src/server.rs:4004-4041`).
None is in the platform repository.

Filed: none. Every gap here is stale or imprecise text, and the caps went
to defects with behavioural effect.

Already recorded:

- The SQLite watcher removal (C-2) is recorded, resolved, in
  `issues/2026-11-26-the-account-limits-change-fingerprints-miss-the-latest-bindings-and-on-sqlite-move-with-every-commit.org`.
  API.md was not updated.

Over the cap: C-1 through C-7.

### API.md 11189–11659: Authentication Examples, Rate Limiting and Quotas, Observability, Versioning and Compatibility, HCC-AREQ1–6

| Class | Count |
| --- | --- |
| Implemented | 26 |
| DIFFERS | 4 |
| MISSING | 1 |
| CONTRADICTS | 2 |
| UNSPECIFIED | 9 |

Also excluded from the counts: 10 statements that are planned, proposed or
listed as not done, and 1 that is too vague to judge ("per-session success
rates").

HCC-AREQ1–6 are all ☐ "Not met", and the code agrees: none of them is
implemented. They are scheduled as LU-M9..M12 in
`milestones/Live-Upgrades.milestones.org:1876-2000`. The ☐ `/metrics/tokens/history`
endpoint is proposed and has no route.

Filed:

- `fleet-scope-tray-metrics-never-produce-a-fleet-frame-for-the-tray`
  (MISSING, medium).
- `the-front-door-rate-limit-answers-429-without-retry-after` (DIFFERS,
  low–medium).

Already recorded:

- Per-tenant/project/user rate-limit configuration is listed as not done
  in `milestones/REST-Service/REST-Service.status.md:672`.
- The dev-build `+<rev>` capability naming:
  `issues/2026-11-29-builds-reporting-the-same-version-serve-different-api-routes-so-clients-cannot-tell-what-a-server-supports.org`.
- Related to the rate limiter, but a different defect:
  `issues/2026-10-16-the-front-door-rate-limit-trusts-a-client-supplied-x-forwarded-for.org`.

Over the cap: D-1 through D-4.

### API.md 11660–12056: Deployment Topologies, Security Considerations, Example, Alignment with CLI.md, Implementation and Testing Plan, Session Info, Planned Changes

| Class | Count |
| --- | --- |
| Implemented | ~125 (81 "implemented" table rows and 7 correct "planned" rows) |
| DIFFERS | 13 |
| MISSING | 2 groups |
| CONTRADICTS | 4 (all inside the section, each overlapping a DIFFERS) |
| UNSPECIFIED | 4 |

For the 81 implemented rows, the audit checked that the route and method
are registered and that the CLI or client calls them. It did not check
each handler's full semantics.

Filed:

- `the-session-sse-stream-does-not-carry-the-event-taxonomy-the-rest-spec-documents`
  (DIFFERS, owner decision).

Already recorded:

- The parity test against `specs/CLI/snapshot.md` failing, and the
  `ah task --schedule` row:
  `issues/2026-11-13-ah-cli-tests-fail-on-a-clean-origin-agents-and-nothing-records-which.org`.
  A second cause no record names: the `partial` row 11764, added in
  `749ef4043e`, is rejected by `crates/ah-cli/tests/complete_rest_m18_cli.rs:1167`.
- The session feedback respond route:
  `issues/2026-11-24-a-persons-answer-to-a-held-question-from-the-webui-is-never-delivered.org`.
  Its "no route" observation is outdated: `server.rs:2796` registers the
  route at the tip.

Over the cap: E-1 through E-12.

### Direct-Sandbox-Launch.md 1–1018

All 1018 lines were read.

| Class | Count |
| --- | --- |
| Implemented | 50 |
| DIFFERS | 9 |
| MISSING | 1 |
| CONTRADICTS | 2 |
| UNSPECIFIED | 11 |

The Docker/KVM section (624–799) and the Host-integrations section
(801–871) are `[status:approved]` but not implemented. Their bodies were
read but not traced in detail. Docker/KVM's own status row says "not
implemented". For Host integrations, see the Status-line corrections.

Filed:

- `a-forged-sandbox-job-cleanup-token-terminates-any-cloud-instance-or-same-user-process-it-names`
  (DIFFERS, security, high).
- `on-a-postgresql-hub-cloud-vm-sandbox-jobs-lease-in-sqlite-while-the-reconciler-reads-postgresql-and-reaps-their-instances`
  (DIFFERS, medium).

Already recorded:

- F-5, daemon and launcher variables reaching the job, is recorded in part
  in `issues/2026-12-05-a-sandboxed-operation-program-sees-variables-ah-sandbox-adds.org`.

Over the cap: F-1 through F-8.

## Status-line corrections

- API.md:9643, import-credentials "Status: Stub … hardcoded
  `success: false`". The endpoint imports through `OnboardingBackend`
  (`crates/ah-rest-server/src/handlers/onboard.rs:836-870`).
- API.md:9702, complete "Status: Stub … persistence pending". It writes
  `[onboarding].completed` (`onboard.rs:1025-1032`).
- API.md:10574, Session Telemetry Ingest "approval: pending". It is
  implemented and wired (`server.rs:2644-2655`), with an e2e test at
  `crates/ah-cli/tests/sandbox_necessary_services.rs:668`.
- API.md:11702 and prose 11818–11822, `ah task create --remote-server`
  "not wired". It is wired: `crates/ah-cli/src/task.rs:1162`
  `resolve_execution_route`; test `explicit_remote_server_routes_to_that_server`.
- API.md:11777, `ah manager join` planned. It is partly wired: github and
  gitlab POST `/chat/start-tokens` (`manager.rs:955-962`).
- API.md:11780–11784, `ah manager rooms invite|list|show|revoke` and the
  chat webhook route, planned. Both are implemented (`manager.rs:1273-1364`;
  `server.rs:3670,3923,3935-3937`).
- API.md:11796–11808, scheduled-task routes and CLI, planned. They are
  implemented (`server.rs:3466-3520`; `scheduled_task.rs`). But the notes
  "next 5 fires" and "surfaced inline by `show`" do not hold yet.
- API.md:11811, `ah session run <PROCESS>`, planned. It is implemented for
  local sessions (`crates/ah-cli/src/session_run.rs`).
- API.md:12050, ☐ "durable operation lifecycle APIs …". GW1–GW4 are done
  (`server.rs:1849-1920`; `milestones/2026-10-06-Graph-Workflows-and-Triggers.milestones.org`).
  Trigger ingestion/history, publication, preview and replay remain planned.
- Direct-Sandbox-Launch.md:1010, "`local-sandbox` (macOS, Windows) launcher
  runs; not yet gated". Neither half holds:
  - On Windows every sandbox-job endpoint answers 501, by design since
    `9a1e794567` (`crates/ah-cli/src/sandbox_jobs.rs:236-273`).
  - macOS has no crash-safe teardown (F-6).
- Direct-Sandbox-Launch.md:512, `allowNestedSandbox` `[status:proposed]`.
  It is implemented (`crates/ah-rest-api-contract/src/sandbox_jobs.rs:191,270`;
  `crates/ah-cli/src/sandbox.rs:5552`), and the status table has no row for
  it.
- Direct-Sandbox-Launch.md:801–871, Host integrations `[status:approved]`.
  There is no code and none of the named tests exists. The status table
  lacks a "not implemented" row.
- Plans:
  - `milestones/REST-Service/REST-Service.status.md:318` ticks "429 with
    Retry-After", which is false (filed).
  - The same file's M12 (:625) is "Not Started" while the draft items are
    done, and `/repos` and `/workspaces` are implemented but unchecked.
  - `milestones/Fleet-Connect.milestones.org` M7 is "completed", but its
    two e2e tests do not exist (filed).
  - `milestones/Extras.milestones.org` EX13 (:2607) is "completed" without
    the options routes (filed). EX15 (:2747) is "completed" without an
    offered-set editor (filed).
  - `milestones/Multi-OS-Testing.status.md` M9 ticks the fence/host SSE
    relay, which only mock injection covers (A-3).

## Unspecified behaviour noticed

- Onboarding:
  - select-tools answers 409 on an admin pin.
  - browser-profiles and migrate-cookies answer 403 on multi-tenant servers.
  - select-tools, complete, enable-fskit and import-credentials have no
    such guard and write the server host's configuration for any
    authenticated user. This is security-relevant: see the owner questions.
- Extensions:
  - `POST /api/v1/extensions` (add-from-file, any server-local `from`) and
    `DELETE /api/v1/extensions/{name}` have no role check and edit the
    host-wide default set.
  - install/plan reads any `marketplace` path.
  - Install also adds to the host-wide default set.
- Config reload:
  - the `servers` subsystem needs a platform admin on multi-tenant servers;
  - the first reload reports the whole catalog as `added`;
  - snapshots are per organization, in memory, and lost on restart.
- Execution profiles:
  - preview and publish accept `configuredAccounts`;
  - contracts carry `llmPolicy` and `contraction`.
- LLM proxy:
  - the bus caps organizations at 4096;
  - registration needs non-empty `name_constraints.permitted_dns`;
  - the `llm-usage:write` scope also admits `/llm-proxy/switch-requests`.
- Unknown-field refusals answer 422 from axum, not 400, across several
  routes.
- Rate limiting:
  - `rate_limit.burst_size` is parsed but unused;
  - the exemption compares `/version` against full paths, so
    `/api/v1/version` and `/api/v1/healthz` are rate-limited;
  - an unknown `scope` on `/metrics/tokens` is treated as local.
- Executor `Hello.version` is hard-coded `"1.0.0"`
  (`crates/ah-connectivity/src/control_messages.rs:179`).
- Response types such as `FleetBalanceSnapshot` use `deny_unknown_fields`.
  That is an input for LU-M10 and HCC-AREQ3 rule 1.
- The AgentHarborFS manifest ETag is unquoted and there is no
  If-None-Match handling.
- `/info` adds `workspacePath` and `workingCopyMode`.
- Sandbox jobs:
  - the limits and the idempotency window are hard-coded;
  - idempotency keys over 256 bytes are silently ignored;
  - cloud-vm ignores `sandbox` options and `workingDirectory`, and its env
    is request-only;
  - a cloud-vm `stdin` of up to 1 MiB goes into EC2 user data (16 KB).

## Questions for the owner

1. Cleanup tokens: MAC them under the server key, and tag-verify `vmId`
   before any terminate? (filed: forged cleanup token)
2. Marketplace env var: `AH_EXTENSIONS_MARKETPLACE` or
   `AH_EXTRAS_MARKETPLACE`? Is the admin-managed offered set still wanted,
   and where does it live? (filed)
3. Session SSE taxonomy: rewrite the spec block to the snake_case wire, or
   build the camelCase projection? (filed)
4. Onboarding casing: API.md to snake_case, or the wire to camelCase?
   (filed)
5. Should the onboarding POSTs, add-from-file and install/plan be refused,
   or confined, on multi-tenant servers? Should browse, publish and
   install/plan stop taking server paths from the caller?
6. Fleet tray metrics: should the daemon serve fleet frames without
   `?scope=fleet`? Should the rollup be per principal or per organization?
   And how should "clients MUST NOT aggregate" (API.md:11209-11211) be
   reconciled with the daemon's multi-server merge (Auto-Daemonization.md
   § Multi-Server Aggregation)? (D-1)
7. `ah remote agents|runtimes|executors|repos|starting-points`: build them,
   or remap them to `ah executor list` and the local `ah starting-points`?
   (E-2, A-5)
8. Does "destroyed with no further grace" at TTL exclude the 10 s destroy
   grace? Should `idleTimeout` be refused for cloud-vm? (F-7, F-8)
9. Should config reload with no subsystems named include `servers`?
   Should removal → disabled cover team, workspace and repo enablement?
   (B-2, B-3)
10. Should budget-type 429s (`BudgetExhausted`, `ReadBudgetExhausted`) also
    carry `Retry-After`?
11. Should the editor stash pid be bound to the caller, or should
    API.md:11933-11934 be reworded? (E-12)

## Extra gaps over the caps

These were verified as described, unless marked "agent-reported". They
were not filed, because the cap of 12 went to the defects with more
effect. Lines are API.md lines unless the item names another file.

### Draft Task Management through Extensions

- A-1. 9548: the server never rebroadcasts fleet fence/host events. Only
  tests construct `SessionEvent::fleet_host` and `fleet_fence`.
  Agent-reported.
- A-2. 9851–9853: "A missing `category` … is `400`". The handler returns
  the listing (`workspace_templates.rs:200-204`, since `dc041346ef`).
  `crates/ah-rest-server/tests/workspace_template_catalog.rs:114` still
  asserts 400, so it is expected to fail at the tip (not run).
- A-3. 10161–10180: the `effectiveExtensions` / `excluded` resolution
  shape is in no contract type. Agent-reported.
- A-4. 9544 and 12038: `/info` follower `health` is always `"unknown"`
  (`crates/ah-rest-server/src/handlers/sessions.rs:17858-17861`), not "the
  server's current view and recent QUIC/SSH checks".
- A-5. 9535 and 9540: `ah remote repos` does not exist. `Commands` in
  `crates/ah-cli/src/lib.rs:466` has no `remote`.
- A-6. 9556–9595: onboarding status:
  - it reports placeholder values: `/usr/bin/{id}`, `configPath` None,
    `running: false`;
  - it omits null keys instead of sending `null` (`onboard.rs:39-51,556-597`).
- A-7. 9667–9690: migrate-cookies `source` is the directory name on
  success and the full path on failure.

### Sandbox Profiles through Inbound Email

- B-1. 10271: a preview naming another team's `revision` answers 200 with
  an `unknown-revision` diagnostic, not 404 (`preview.rs:223-229`). It
  leaks nothing.
- B-2. 10366–10367 and 10375: with no subsystems named, reload covers only
  `marketplace`, and the JSON body cannot be omitted
  (`crates/ah-rest-server/src/handlers/config_reload.rs:182-184`).
  Verified.
- B-3. 10408–10412: removal → disabled reads only the org-scope fragment
  (`config_reload.rs:385-404`). Verified.
- B-4. 10598–10609: the login-mailboxes table omits some refusals:
  - `400 invalid-request` for a non-UUID nonce;
  - `400 confirmation-domain-refused` on open;
  - `500 internal` on take.
- B-5 (CONTRADICTS). 10584: the closed answer list for inbound mail omits
  the 429 that `specs/Communication-Channels.md:326-342` specifies and
  `middleware/rate_limit.rs:328` implements.
- B-6. 10541: a negative or non-integer test-export `timeoutSecs` answers
  422, not 400.
- B-7. 10297: the 422 on publish carries its diagnostics as text in
  `detail`, not as structured fields.

### Remote LLM Proxy through Plan worth

- C-1 (DIFFERS and CONTRADICTS). 10659–10661: "The server has no TLS
  listener of its own". The `--rest-tls-dir` listener exists, and
  `require_token_channel` accepts requests that arrive on it
  (`crates/ah-rest-server/src/handlers/llm_proxy.rs:191-216`). It
  contradicts `specs/CLI/server.md:312`. Verified.
- C-2 (DIFFERS and CONTRADICTS). 11076–11080: the SQLite `PRAGMA
  data_version` watcher is gone; on SQLite the database is watched only
  through in-process notification
  (`crates/ah-local-db/src/account_limit_changes.rs:14-27,155-160`). It
  contradicts `specs/Account-Limits-Dashboard.md:5505-5519`. Verified.
- C-3. 10936–10937: a malformed context answer gets 422 for a schema
  error, or is accepted with 200 and handed to the caller as
  `holder_error`, never 400.
- C-4. 10703–10706: `Json` is extracted before authentication, so `{}`
  with no credential answers 422, not 401.
- C-5. 10722–10723: `vault_device` accepts 1–128 hex characters, not
  exactly 32.
- C-6. 11082–11083: the `refreshed` rows are written outside the batch
  transaction. 11150–11155: the bulk refresh answers 503 with no
  scheduler, and gives up on an account after 2 host-cap waits.
- C-7 (CONTRADICTS, inside the section). 10853–10855 ("any other answer is
  final") against 10796–10797 (a refused batch is split to isolate the
  bad item).

### Authentication Examples through HCC-AREQ6

- D-1 (CONTRADICTS). 11209–11211, "clients MUST NOT aggregate", against
  `specs/Auto-Daemonization.md:2810-2816`, where the daemon sums frames
  (`tray_metrics.rs:1025` `merge`).
- D-2 (CONTRADICTS). 11217–11218 says "original four fields";
  `specs/Agent-Harbor-GUI.md:510-515` and the code have five.
- D-3. 11277: provision → run → delivery spans do not exist; only
  `ah.campaign` and `ah.session` spans exist. Agent-reported.
- D-4. 11246–11247: a repeated `detail` value (`accounts,accounts`) is
  accepted on purpose (`fleet_balance.rs:675`). The wording is ambiguous.

### Deployment Topologies through Planned Changes

- E-1. 11842–11843 ("`stop` alias `cancel`") against row 11717. `ah
  session cancel` sends `DELETE /api/v1/sessions/{id}`
  (`crates/ah-cli/src/session_cmd.rs:1659-1674`), not POST /stop.
  Verified.
- E-2. 11892–11894 and 11901–11902: `ah remote agents|runtimes|executors|repos|starting-points`
  are absent. The local `ah starting-points` reads the local DB, not REST.
- E-3 (CONTRADICTS with row 11810). 11860–11861 and 11911–11912: `ah
  session attach` is described as local-only, but it uses WS
  `/api/v1/sessions/{id}/terminal` (`session_attach.rs:238`).
- E-4 (CONTRADICTS with row 11811). 11857–11859: `ah session run <IDE>` is
  described as emitting a deep link; it runs a process (`session_run.rs`).
- E-5. 11838–11839: `ah session tail --follow` polls `/logs` every 2 s
  instead of using SSE (`session_cmd.rs:5551`).
- E-6. 11852: `ah session branch` takes `--moment`, not a positional
  `<MOMENT>`.
- E-7. 11903–11907: `ah agent followers list` reads local config, not QUIC
  or `/info`. The command is `ah agent followers sync-fence`, not `ah agent
  sync-fence`.
- E-8. 11826: `ah task milestones` has no CLI command.
- E-9. 11870: `ah branch list` has no `--task` filter.
- E-10. 11876–11879: feedback `--task` is required, and respond takes
  `--response-json`, `--response-file` or `--text`, not `--json <FILE>`.
- E-11. 11978: `retarget_message: null` is omitted
  (`skip_serializing_if`), not sent as null.
- E-12. 11933–11934: the `editor_pid` is caller-supplied. Any caller
  authorised for the session can read any pid's stash
  (`crates/ah-rest-server/src/handlers/editor_support.rs:266`).
  Security-relevant wording.
- E-13. 11694: "must match the table in CLI.md". The test compares
  against `specs/CLI/snapshot.md`, and the tables differ (see Already
  recorded).

### Direct-Sandbox-Launch.md

- F-1. 361–363: the "`leaked` gauge … logged at WARN under
  `ah::sandbox_jobs::cloud_vm`" alert is missing. `set_leaked` only stores
  the value (`crates/ah-cli/src/agent/reconciler.rs:318,963`), and
  `runtime.rs:3199` discards the metrics. Verified (MISSING).
- F-2. 528–530: an `Idempotency-Key` replay is not honoured for 24 h. The
  key is dropped with the tombstone after 1 h
  (`crates/ah-rest-server/src/sandbox_jobs/mod.rs:1436-1441`), and the
  lookup runs after validation. Verified.
- F-3. 73 and 497: Windows `local-sandbox` answers 501 (see Status-line
  corrections).
- F-4. 904: a well-formed token whose payload is malformed answers 500,
  not 400 (`process_backend.rs:173`, `sandbox_jobs_cloud_vm.rs:523-531`).
- F-5. 494–499: daemon and launcher variables (`AH_HOME`,
  `AH_DAEMON_DB_PATH`, the snapshots socket) reach the job's environment.
  Partly recorded (see above).
- F-6. 226–227 and 372–385: on macOS, token and startup teardown free
  nothing: no start time, no tagged-process sweep, no parent-death signal
  (`process_backend.rs:333-400`).
- F-7. 196–197: `idleTimeout` always fires on cloud-vm, which writes no
  logs (`mod.rs:1406-1417`).
- F-8. 193: TTL teardown applies the 10 s destroy grace (an owner
  question).
- F-9 (CONTRADICTS). 107 against 911: the example id is 26 base32
  characters, but the format is `sbj_` + 32 hex characters.
- F-10 (CONTRADICTS). 518–519 says "ignored … and rejected"; table 134
  against 299–300 disagree on the cloud-vm `exitCode`.

## Out-of-scope candidates

| Statement | Owning group |
| --- | --- |
| `specs/configuration-keys-inventory.md:253`: the `extensions.marketplace` key is documented, but the server never reads it | ah-top |
| `specs/Extensions.md:2029`: the `AH_EXTENSIONS_MARKETPLACE` name (same as the filed env-var issue) | ah-top |
| `specs/Remote-LLM-Proxy-Trust.md:1892`: "no TLS listener of its own" (as C-1) | ah-top |
| `specs/Auto-Daemonization.md:2802`: all servers unreachable gives `local` + degraded, but the code gives `fleet` + degraded | ah-top |
| `specs/Account-Limits-Dashboard.md:4983`: a 1–30 s back-off, against HCC-AREQ4's decided 1–60 s | ah-top |
| `specs/Remote-Test-Execution.md`: `startingPoint {repo, ref}` omits the required `kind` | ah-top |
| `specs/CLI/config.md:127-133`: reload defaults and `AH_EXTENSIONS_MARKETPLACE` (as B-2 and the filed env-var issue) | ah-cli |
| `specs/CLI/runtime.md:11-23`: the nonexistent `ah remote agents`, `runtimes` and `executors` | ah-cli |
| `specs/CLI/snapshot.md:581-690`: stale planned rows that duplicate API.md's | ah-cli |
| `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §31: proposed, but implemented as described | ah-sandboxing |
| API.md 8760–8780 (chunk 3): leader event ingestion uses the same `fenceStarted` / `ts` names as the filed SSE issue | REST API.md chunk 3 audit |

## Not read, or not fully verified

- Connector catalog, API.md 9857–9946 (agent-proposed): spot-checked only.
- Credential status, 9948–10052: the codes, the multi-tenant 404 and the
  TTL were checked, but not the vault/OAuth semantics.
- These internals were taken from their module docs, without line-by-line
  reading:
  - `ah_otel::relay` forwarding;
  - the `InboundLoginMailboxOwners` SQL;
  - the AL26 fallback chain;
  - AL45 sorting;
  - the AWS adapter beyond `create_vm_with_user_data`.
- Implemented rows of the CLI alignment table (11700–11812): registration
  and the CLI call path were checked, but not full handler semantics.
- The "scaled cluster" topology (11663): multi-replica API and the shared
  queue were not verified.
- The secret-redaction bullet (11668): verified only for the shared and
  redacted views.
- Direct-Sandbox-Launch.md 624–871 (approved, not implemented): read, not
  traced.

No section was left unread.
