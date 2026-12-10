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
| One-Click-Cloud-Launchers.md | 1318 | audited (sub-agent, Opus) |
| OpenTelemetry-Observability-Export.md | 1322 | audited (sub-agent, Opus) |
| Native-Session-Migration.md | 840 | pending |
| Named-Starting-Points.md | 496 | audited (sub-agent, Opus) |
| Organizational-Context.md | 749 | pending |
| Organizations-and-Teams.md | 559 | pending |
| Negotiated-Access-Standard.md | 593 | pending |
| Outbound-Secret-Shielding.md | 432 | audited (sub-agent, Opus) |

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

## Named-Starting-Points.md

Implementation: `crates/ah-named-starting-points`, `crates/ah-config-types`,
`crates/ah-cli/src/starting_points.rs`, `crates/ah-rest-server/src/{handlers/named_starting_points,named_starting_point_maintenance,admission}.rs`,
`crates/ah-cache-algebra`.

- OK:
  - every refusal code (`two-sources`, `empty-selection`, `path-outside-repository`,
    `enforced-path-isolation`, `unknown-materializer`, `unknown-cache-mode`,
    `invalid-cache-backend`, `invalid-tracked-ref`), the name and `ws_` rules, and the JSON Schema;
  - a cross-workspace definition is refused;
  - layer precedence (whole definitions, never merged) and trust tiers;
  - the content digest, resolution, the focus report and the staleness stamp, with a bounded,
    redacted ls-remote and `RecordedRefHeads`;
  - the CLI `list/show/resolve` and the three REST GET routes (team-scoped, 409 when unresolved);
  - preparation (untrusted recipe and backend mismatch refused) and the maintenance defaults and
    backoff;
  - the NSP-AREQ12 admission diagnostics (`session-accounts-undetermined`,
    `reported-accounts-not-held`, `session-history-undetermined`, …) and the sub-session refusal;
  - the contraction display, the cache-algebra conformance names, and the delivery SSH pinning.
- MISSING (medium): the server never reads the workspace file's definitions →
  `issues/2026-12-10-the-server-never-reads-starting-point-definitions-from-the-enrolled-workspace-file.org`
- CONTRADICTS (low): CLI local resolution vs REST only →
  `issues/2026-12-10-named-starting-points-md-says-the-cli-resolves-starting-points-locally-and-also-that-it-reads-only-through-rest.org`
- DIFFERS (low): a structural error names no field →
  `issues/2026-12-10-a-structural-error-in-a-starting-point-definition-names-no-field.org`
- Already recorded: a `paths` launch is admitted and then fails at dispatch →
  `issues/2026-11-21-a-launch-from-a-path-subset-starting-point-is-admitted-and-then-refused-at-dispatch.org`
- Could not check in depth: the cache backends' algebraic laws (NSP2), the Reprobuild backend and
  delivery layout (NSP7/8), crash-recovery abort points, the sparse-cone view (NSP6), AWS delivery
  (NSP10), and the sealing of contraction records.

## One-Click-Cloud-Launchers.md

Implementation: `packaging/cloud-launchers/`, `crates/ah-cloud-bootstrap`,
`crates/ah-cli/src/server/{hub_selection,bootstrap_token}.rs`, `nix/nixos-modules/ah-fleet-hub.nix`,
`nix/ah-oss-hub-appliance.nix`, `.github/workflows/cloud-launcher-release.yml`, `release/`.

- OK:
  - the runtime selector (grammar, mode precedence, custom-file checks, memory floor, atomic
    record, drift, `--reset`);
  - unit gating and ordering;
  - ACME through lego (timers, renew window, placeholder certificate) and the internal CA;
  - `ah server status`;
  - the volume layout and SQLite/pgBackRest backups;
  - single-owner PostgreSQL;
  - the bootstrap token format, claim and redeem endpoint;
  - `/healthz` and the container form;
  - the per-provider template details (IMDSv2, encryption, retention, devices, firewall);
  - the release pipeline's permissions;
  - one image per architecture;
  - the §8 VM-test coverage.
- MISSING (medium):
  - recovery onto a retained volume (milestone M8 planned; the spec and guide present it as
    available) →
    `issues/2026-12-10-the-cloud-launcher-guide-and-spec-describe-recovery-onto-a-retained-volume-that-no-launcher-supports.org`
  - the DigitalOcean image runs no hub →
    `issues/2026-12-10-the-digitalocean-marketplace-image-installs-no-hub-units.org`
- DIFFERS (medium): the templates accept TLS inputs the selector refuses →
  `issues/2026-12-10-cloud-launcher-templates-create-an-instance-for-tls-inputs-the-boot-time-selector-refuses.org`
- DIFFERS (low):
  - the OCI deploy link is listed →
    `issues/2026-12-10-the-readme-and-guide-link-deploy-to-oracle-cloud-though-the-oci-launcher-is-to-stay-unlisted.org`
  - the spec says server status is not implemented →
    `issues/2026-12-10-one-click-cloud-launchers-md-still-says-the-server-status-endpoint-is-not-implemented.org`
  - the `acme/` owner →
    `issues/2026-12-10-the-hub-acme-directory-is-owned-by-the-hub-account-not-the-tls-front.org`
  - the root volume size →
    `issues/2026-12-10-cloud-launchers-provision-a-30-or-50-gib-root-volume-where-the-spec-says-20-gib.org`
- MISSING (low): the NoEcho bootstrap pre-seed →
  `issues/2026-12-10-no-cloud-launcher-can-pre-seed-the-bootstrap-secret-through-a-noecho-parameter.org`
- CONTRADICTS (low): "selection unit still not implemented" →
  `issues/2026-12-10-one-click-cloud-launchers-md-says-the-hub-selection-unit-is-still-not-implemented.org`
- UNSPECIFIED (no issue filed): custom TLS mode requires a PKCS#8 key and refuses PKCS#1 and SEC1
  keys (`hub_selection.rs:708-716`); the arm64 image leg runs on the GitHub-hosted
  `ubuntu-24.04-arm` when `CI_RUNNER_MODE=github-hosted` (`cloud-launcher-release.yml:145`).
- Already recorded: the `ubuntu` vs `admin` SSH user in the spec (milestones/…:552, item 5).
- Could not check: builds and VM tests, `terraform validate`, `bicep build`, real cloud behaviour,
  nginx proxying, the `eph-linux-arm64` runner facts.

## Outbound-Secret-Shielding.md

Implementation: `crates/llm-api-proxy` (`request_shield.rs`, `secret_shielding.rs`,
`shielding_launch.rs`, `response_rehydrate.rs`, `mitm.rs`), `crates/ah-config-types`
(`secret_shielding.rs`, `policy_floor.rs`), `crates/ah-cli/src/agent_launchers.rs`,
`crates/ah-tui/src/record.rs`, `crates/ah-mcp-egress`. Cross-checked against LLM-Request-Capture.md
and AHR-Event-Fusion.md.

- OK:
  - the trust class is resolved first, and `trusted-local` is refused under a grant;
  - the rehydrator needs a `TrustedLocalWitness`, so there is no un-shield path for third-party
    sessions;
  - a co-located broker is refused;
  - known-value loading (files, dotenv, env, literals, `min-length` 8, open-time checks);
  - a bijective, stable map with random tokens;
  - Aho-Corasick over JSON leaves;
  - encoding variants are detected;
  - gzip and deflate bodies are scanned;
  - streaming SSE rehydration with a carry tail;
  - the off/on/strict semantics for HTTP/1.1 and HTTP/2 inference bodies;
  - the CLI flags and the `[secret-shielding]` keys and merge;
  - the department registry;
  - the map is never logged;
  - the bake-off harness;
  - the `ah-mcp-egress` scan model.
- SECURITY, reported to audit-mgr at ~11:10:
  - DIFFERS (high): WebSocket inference traffic is not shielded → `issues/2026-12-10-websocket-inference-traffic-is-never-secret-shielded-even-in-strict-mode.org`
  - DIFFERS (high): a third-party grant floors at `on`, not full/strict → `issues/2026-12-10-a-third-party-grant-runs-secret-shielding-best-effort-not-strict-full-as-three-specs-require.org`
  - MISSING (high; planned M7, which the spec presents as current): placeholder-only env and masked files → `issues/2026-12-10-a-third-party-no-store-agent-still-receives-the-real-secret-env-vars-and-files.org`
  - DIFFERS (medium): non-inference provider-host bodies bypass the shield → `issues/2026-12-10-non-inference-provider-host-bodies-bypass-secret-shielding-in-every-mode.org`
- DIFFERS (medium):
  - encoding variants rehydrate to the raw value (planned M8; the spec says "as of M5") → `issues/2026-12-10-shielded-encoding-variants-rehydrate-to-the-raw-value-not-the-encoding-the-request-carried.org`
  - the AHR event fields → `issues/2026-12-10-secret-shielded-ahr-events-carry-the-placeholder-and-exact-counts-not-secret-id-class-and-count-bucket.org`
  - the posture is reported `full` from env → `issues/2026-12-10-the-recorder-reports-secret-shielding-full-from-environment-variables-alone.org`
- MISSING (medium):
  - backstop events → `issues/2026-12-10-pattern-backstop-hits-emit-no-detection-event-in-production.org`
  - the strict + `--no-monitoring` refusal → `issues/2026-12-10-secret-shield-strict-with-no-monitoring-is-not-rejected.org`
  - REST `secretShielding` → `issues/2026-12-10-the-rest-secretshielding-session-parameter-is-parsed-and-never-applied.org`
- MISSING (low):
  - store references → `issues/2026-12-10-secret-shielding-store-references-in-values-are-shielded-as-literals.org`
  - context-phrase neutralization → `issues/2026-12-10-secret-shielding-does-no-context-phrase-neutralization.org`
- CONTRADICTS (low):
  - four self-contradictions → `issues/2026-12-10-outbound-secret-shielding-md-contradicts-itself-on-restore-the-token-format-and-the-opt-in.org`
  - cited test files → `issues/2026-12-10-outbound-secret-shielding-md-cites-two-test-files-that-hold-no-shielding-tests.org`
- UNSPECIFIED (low, no issue filed): the proxy treats an unknown `--secret-shield-mode` spelling as
  `off` (`shielding_launch.rs:36,61-65`). A typo silently disables shielding.
- Related, already recorded:
  - `issues/2026-11-15-the-mitm-judges-an-inference-endpoint-on-the-raw-target-…`
  - `issues/2026-12-08-the-capture-reads-no-zstd-coded-request-body.org`
- Could not check: the platform relay at `/tp/{cid}/relay` (lives in `platform/`, not in this
  repo); the platform Third-Party-Web-Integration floor text; whether AHR response bodies are
  captured before rehydration.

## OpenTelemetry-Observability-Export.md

Implementation: `crates/ah-otel`, `crates/ah-config-types/src/telemetry.rs`,
`crates/ah-cli/src/telemetry.rs`, `crates/ah-analytics/src/otel.rs`, `crates/llm-api-proxy/src/metrics`,
`crates/ah-rest-server/src/campaign_telemetry.rs`.

- OK:
  - config keys, defaults and validation;
  - vendor presets (Langfuse, Datadog, Grafana, Honeycomb) and credential handling;
  - the telemetry shield (single emit path, scanners, URL stripper, `redactions_applied`);
  - W3C trace context and header stripping;
  - launch and lifecycle env (`AH_TELEMETRY_*`), the daemon floor and flush;
  - the campaign span (except `ah.task_id`);
  - the trusted-layer floor;
  - the sandbox relay ingest codes;
  - pipeline eviction and back-off, and the status dir;
  - `ah telemetry status`/`test-export` and REST test-export;
  - the resource sampler constants.
- MISSING (medium): `partial_success` is ignored → `issues/2026-12-10-the-otel-exporter-ignores-otlp-partial-success-so-rejected-spans-count-as-exported.org`
- CONTRADICTS (medium): "campaign complete" while `ah.task_id`, epoch-derived span ids and the
  recorder `service.instance.id` are planned M9/M10 → `issues/2026-12-10-the-otel-spec-says-its-campaign-is-complete-but-relies-on-the-planned-m9-and-m10.org`
- MISSING (low): no Prometheus scrape → `issues/2026-12-10-there-is-no-prometheus-metrics-scrape-of-the-otel-instruments.org`
- CONTRADICTS (low): the `ah.active_proxy.*` table → `issues/2026-12-10-the-otel-llm-span-table-puts-active-proxy-status-on-the-generation-span-with-four-values.org`
- Already recorded, not refiled:
  - `ah.spend.budget.utilization` has no producer → `issues/2026-11-30-the-otel-budget-utilization-gauge-is-listed-but-nothing-produces-it.org`
  - no `gen_ai.client.operation.duration`, no proxy metrics, requested vs served model →
    `issues/2026-11-16-llm-api-proxy-exports-no-token-or-cost-metric-and-the-recorders-metric-names-the-requested-model.org`
  - the issues listed in the spec's own status block.
- Could not check: runtime turn boundaries, snapshot association timing, WebSocket turn spans, relay
  delivery on non-Linux sandboxes.
