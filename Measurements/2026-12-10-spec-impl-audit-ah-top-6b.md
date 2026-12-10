# Spec-vs-implementation audit: ah-top-6b (top-level `specs/N*.md`, `specs/O*.md`)

Session `xps-nixos:audit-ah-top-6b@audit-mgr`, 2026-12-10. Read-only audit of the
specs against the code and tests at `origin/agents` =
`180492580f716245a328e52dc36e073875986312` (cited `@1804925`). Nothing was built or run.
Every finding was checked against `issues/` and the shared claim ledger
(`audit-claim`) before it was filed.

Classes: OK, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

## Sections

| Spec | Lines | Status |
| ---- | ----- | ------ |
| Output-Modes.md | 54 | audited |
| One-Shot-LLM-Calls.md | 369 | audited |
| Notification-Routing.md | 1809 | audited (sub-agent, Opus) |
| One-Click-Cloud-Launchers.md | 1318 | pending |
| OpenTelemetry-Observability-Export.md | 1322 | pending |
| Native-Session-Migration.md | 840 | pending |
| Named-Starting-Points.md | 496 | pending |
| Organizational-Context.md | 749 | pending |
| Organizations-and-Teams.md | 559 | pending |
| Negotiated-Access-Standard.md | 593 | pending |
| Outbound-Secret-Shielding.md | 432 | pending |

## Output-Modes.md

- OK: the four formats and two flavors, their CLI flags and defaults
  (`ah-domain-types/src/task.rs:446-605`); `nonInteractive` (CLI `--non-interactive`, REST
  `output.nonInteractive`); global `--json` sets `--output-format json` for `ah agent start`
  (`ah-cli/src/main.rs:1036-1039`). Without an ACP command, `flavor: ah` falls back to the native
  agent (`ah-core/src/agent_executor.rs:1008`).
- DIFFERS (medium): REST `output.strict` does not exist and is dropped silently →
  `issues/2026-12-10-post-api-v1-tasks-has-no-output-strict-field-so-a-strict-request-silently-falls-back.org`
- DIFFERS (low): REST `output.format` and `output.flavor` are required, with no serde default →
  `issues/2026-12-10-rest-output-format-and-flavor-are-required-though-output-modes-gives-them-defaults.org`
- DIFFERS (low): `--agent-ui-style` is case-sensitive and has no `"agent harbor"` alias →
  `issues/2026-12-10-agent-ui-style-rejects-the-case-insensitive-and-spaced-agent-harbor-aliases-the-spec-promises.org`
- Skipped as already claimed: the CLI `--strict-output-spec` is parsed and never read
  (ah-3p-b, `GitHub-Copilot-CLI.md:319`, `ah-cli/src/agent/start.rs:3935`).
- Not checked in depth: whether the direct launchers (`ah claude` …) honour global `--json` on a
  local launch. `agent_launchers.rs:3849` sets it only with a server target.

## One-Shot-LLM-Calls.md

Implementation: `crates/ah-llm-oneshot`, `ah-lib/agent-config/one-shot.toml`.

- OK: the inputs (other than `provider`), the typed failures and their codes (`failure.rs`), the
  tier → model lookup with `no_fast_model`/`no_tier_model` and no substitute, `no_one_shot_mode`
  for an agent with no row or below every row's version, the fresh scratch directory removed after
  the call, a closed stdin, its own process group killed at the deadline (SIGTERM, then SIGKILL),
  JSON answers validated against the schema and the raw text kept on `invalid_answer`, the schema
  file inside the work directory, Claude's `--safe-mode`, `--no-session-persistence` and
  `--tools ""`, the hold-out of Codex, Gemini CLI and agy, and the warm-session defaults
  (300 s idle, 20 turns) with `/clear` as the fresh-thread command.
- DIFFERS (medium): the spec's OpenCode, Grok and Cursor rows are not shipped and have no
  output reader →
  `issues/2026-12-10-the-shipped-one-shot-table-leaves-out-opencode-grok-and-cursor-which-the-spec-lists-as-first-rows.org`
- MISSING (low): no per-call `provider` input →
  `issues/2026-12-10-a-one-shot-request-has-no-provider-input.org`
- DIFFERS (low, latent): the warm-session key is not per user and purpose →
  `issues/2026-12-10-a-warm-one-shot-session-is-shared-across-users-and-purposes.org`
- Already recorded, not refiled:
  - the account is not reported (`OneShotAnswer.account` is always `None`), and there is no
    `auxiliary` role, `purpose` or `context` on the usage record →
    `issues/2026-12-09-a-one-shot-ah-launch-tells-its-caller-neither-the-serving-account-nor-why-it-found-none-and-cannot-be-tagged-auxiliary.org`;
  - warm sessions run `--no-record` →
    `issues/2026-12-09-a-recorded-launch-gives-the-agent-no-input-from-a-pipe.org`;
  - the provider's type is lost →
    `issues/2026-12-09-a-launch-pinned-to-an-llm-provider-drops-its-api-style-so-the-proxy-cannot-convert-for-it.org`;
  - instruction files leak through Codex, Gemini CLI and agy →
    `issues/2026-12-09-a-one-shot-call-through-codex-gemini-cli-or-agy-carries-the-users-own-instruction-files.org`.
- In progress per plan, not counted MISSING: no crate links `ah-llm-oneshot` yet (the voice
  strategy 4 and router callers belong to VUC-T7b, `milestones/2026-11-21-Voice-Use-Cases.milestones.org`).
  The WebUI "Auxiliary calls" list in the LLM Request Viewer does not exist; it depends on the
  `auxiliary` tag above.
- Could not check: anything that needs a run (latency figures, the real harness behaviour).

## Notification-Routing.md

Implementation: `crates/ah-notification-routing`, `crates/ah-rest-server/src/notification_*.rs`,
`crates/ah-cli/src/notify_cmd.rs`.

- OK: the data model (Notification, Recipient, Source, Urgency, ResponsePayload, Delivery and
  states, MatchFilter, FailoverChain, OwnerScope), resolution precedence and termination, the
  built-in Critical, UrgentCall and catch-all routes, first-response-wins with 409 afterwards, the
  level-triggered update and retract, the PresenceAware walk and persisted escalations, the
  reach-order preferences, whereabouts leases, Web Push (payload cap, headers, 404/410 pruning,
  subscription routes), the screen stream, person-answered notifications, the list filters, and
  source-token publishing with `ah notify show/ack/source-token`.
- SECURITY, reported to audit-mgr at 10:40:
  - DIFFERS (high): any tenant member can write tenant and delegated-agent routes →
    `issues/2026-12-10-any-tenant-member-can-create-edit-or-delete-tenant-wide-and-delegated-agent-notification-routes.org`
  - UNSPECIFIED (high): no caller-vs-recipient check on `/notifications` →
    `issues/2026-12-10-any-user-can-read-answer-and-reassign-another-users-notifications-in-the-same-tenant.org`
  - DIFFERS (high): a webhook's `secret_id` is signed with an empty HMAC key →
    `issues/2026-12-10-a-notification-webhook-configured-with-secret-id-is-signed-with-an-empty-hmac-key.org`
- MISSING (medium):
  - quiet hours → `issues/2026-12-10-notification-quiet-hours-are-never-applied.org`
  - the `[notification]` config and TOML bootstrap → `issues/2026-12-10-the-notification-toml-bootstrap-and-config-block-are-not-read.org`
  - the sink registry, route `/test` and `/import-toml` endpoints → `issues/2026-12-10-the-notification-sink-registry-route-test-and-import-toml-endpoints-do-not-exist.org`
  - `ah notify routes|inbox|respond|watch` → `issues/2026-12-10-ah-notify-routes-inbox-respond-and-watch-do-not-exist.org`
- MISSING (low):
  - the MQTT sink → `issues/2026-12-10-there-is-no-mqtt-notification-sink.org`
  - delivery resume after a restart → `issues/2026-12-10-in-flight-notification-deliveries-are-not-resumed-after-a-restart.org`
- DIFFERS (medium):
  - a repeated `idempotency_key` gets 500 → `issues/2026-12-10-publishing-a-notification-with-a-repeated-idempotency-key-returns-500.org`
  - the attention report refuses `camera_presence` and ignores focus → `issues/2026-12-10-attention-reports-in-the-documented-shape-are-refused-and-focus-never-counts-as-input.org`
- DIFFERS (low):
  - `time_of_day` is evaluated in UTC → `issues/2026-12-10-notification-route-time-of-day-windows-are-evaluated-in-utc-not-the-users-timezone.org`
  - `NofM` behaves as first-available → `issues/2026-12-10-nofm-notification-fanout-behaves-as-first-available.org`
  - the Automation built-in route has no failover → `issues/2026-12-10-the-built-in-automation-2fa-captcha-route-has-no-failover.org`
  - the retraction reason is always the same and expiry retracts nothing → `issues/2026-12-10-screen-retractions-always-say-answered-elsewhere-and-expiry-retracts-nothing.org`
  - `/reassign` revives a retracted notification → `issues/2026-12-10-reassign-can-revive-a-retracted-notification.org`
- CONTRADICTS:
  - the feedback integration vs API.md (medium) → `issues/2026-12-10-notification-routings-human-feedback-integration-contradicts-the-feedback-api-as-built-and-specified.org`
  - urgent call rings vs WebUI-PRD WCALL-AREQ1 (medium) → `issues/2026-12-10-urgent-calls-ring-every-surface-at-once-outside-the-notification-router.org`
  - the `channel:telegram:bot1` example (low) → `issues/2026-12-10-notification-routings-channel-telegram-bot1-reach-target-can-never-resolve.org`
- UNSPECIFIED (low, no issue filed):
  - the `ChatSession` and `Email` sink kinds exist, but their production dispatch is a stub;
  - the kinds `DelegatedAgentCostBudgetExhausted` and `ScheduledTaskFailed`;
  - `Sink::deliver` takes a third `sink_config` argument, and `PresenceTracker` has no `idle_secs`;
  - the built-ins live in ah-notification-routing, not in ah-domain-types;
  - `ChannelRouter` was never renamed to `LegacyChannelRouter`;
  - the DB uses `org_id` columns;
  - the VAPID env vars `AH_NOTIFICATION_VAPID_PRIVATE_KEY` and `AH_NOTIFICATION_VAPID_SUBJECT`.
- Already recorded:
  - `issues/2026-12-07-respond-accepts-a-bare-acknowledge-…`
  - `issues/2026-12-08-a-level-triggered-notification-that-expects-no-response-is-recreated-…`
- Probably stale (open, but the code now has the feature; not changed by this audit):
  - `issues/2026-11-27-the-notification-router-never-executes-a-routes-failover-chain.org` (escalation.rs)
  - `…-no-communication-channel-sink-exists…` (notification_reach.rs)
  - `…-notification-routing-relies-on-a-presence-tracker…` (HubPresenceTracker)
- Could not check: timing (retraction within 1 s), live Telegram/Slack, push crypto correctness,
  the WebUI and PWA clients, and the hosted boot path.
