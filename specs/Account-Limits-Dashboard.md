<!-- cspell:ignore claudeai wham cloudcode cloudaicompanion cloudaicompanionProject duetProject retrieveUserQuota loadCodeAssist remainingFraction resetTime modelId tokenType copilot_internal openrouter deepseek moonshot zai ULID upsert upserts skew jitter YYYYMMDDNNNNNN chatwidget Workos Awork gho ericc githubcopilot unregistrable CodexBar moonshotai zhipuai bigmodel currentValue nextResetTime usageDetails underutilization underutilized alertable refetches -->

# Account Limits Dashboard

> **Status:** ☐ Planned. Milestones AL1-AL38 in
> [2026-10-21-Account-Limits-Dashboard.milestones.org](../milestones/2026-10-21-Account-Limits-Dashboard.milestones.org)
> and AL39-AL55 in
> [2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org](../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org).
> Goals are `[status:proposed]` until the developer confirms them. The
> current state of the code is described in [Current state](#current-state),
> verified against `agents` @ `c7326da697` on 2026-10-21, and re-checked
> against `agents` @ `65e7af5401` when the AL0 review was applied. The
> hub as the source of truth (AL39-AL43, operator decision of 2026-10-30)
> is implemented (⚠: the recipe legs and live checks are pending); see [Hub as the source of truth](#hub-as-the-source-of-truth).

## Overview

An operator of Agent Harbor (AH) typically holds several subscription
accounts with each LLM provider: several Claude accounts, several
ChatGPT/Codex accounts, Gemini, Grok, GitHub Copilot, Cursor, and API-key
accounts such as OpenRouter. Each provider enforces usage limits over one or
more windows. Claude, for example, has a 5-hour session window, a weekly
window and per-model weekly windows. Codex has a primary and a secondary
window plus a credit balance. Copilot has a monthly premium-request
allowance. Every credential also expires on its own schedule.

Today the operator cannot see all of this in one place. Agent Harbor keeps
one merged usage snapshot per account in `accounts.toml`. It fills that
snapshot only when the operator runs a foreground command, and only for
Claude and Gemini. No surface shows it.

This spec defines an **account limits dashboard**:

- a store of limit **windows** and credential **expiry facts** in the daemon
  database;
- **collectors** that fill the store, ranked from free (recording headers
  that already pass through the LLM proxy) to expensive (paced headless
  browser scraping);
- a **refresh scheduler** in the daemon;
- **synchronization** of observations from every collection point of the
  operator (devices, executors, the remote proxy) to the **hub**, their
  self-hosted Agent Harbor server;
- five **surfaces** over the same data: REST, the CLI, the TUI (⚠ AL43),
  the WebUI and the Electron app. ⚠ From AL39-AL43 every surface pulls the fleet-wide
  view from the hub, which is the source of truth, and falls back to a
  marked local copy when the hub cannot be reached
  ([Hub as the source of truth](#hub-as-the-source-of-truth)).

It is the reading side of the account-selection machinery in
[Credentials-Management.md](Credentials-Management.md). The same windows
that the dashboard shows feed `SelectionStrategy::Auto` and the rate-limit
wait-out, which today read the merged snapshot.

### Related specifications

- [Credentials-Management.md](Credentials-Management.md): the account
  registry, multi-account selection, the rate-limit wait-out and parking
  (RAR5).
- [Credential-Automation.md](Credential-Automation.md): soft and hard
  credentials, per-executor refresh urgency, the Credentials & Sessions page
  (M12, M13) and capacity planning for weekly resets (M11).
- [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): daemon
  authentication (SDS5), masking, and "display is disclosure".
- [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md): the long-lived proxy on the
  server host.
- [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md),
  [Executor-Enrollment.md](Executor-Enrollment.md) and
  [Remote-Mode.md](Remote-Mode.md): how workstations and executors reach the
  server.
- [Browser-Automation/](Browser-Automation/) and
  [Agent-Browsers/Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md):
  the automation host and its profiles.
- [CLI/credentials.md](CLI/credentials.md): CLI syntax for
  `ah credentials`.
- [CLI/account-limits.md](CLI/account-limits.md): CLI syntax for
  `ah account-limits` (AL34; ⚠ from AL42 it reads the fleet view from the hub).
- [TUI-PRD.md](TUI-PRD.md): the `ah tui` dashboard, which gains a limits
  page (started by AL35, ⚠ AL43, [TUI limits page](#tui-limits-page)).
- [Docs-Site-PRD.md](Docs-Site-PRD.md) (glossary, "Central Hub") and
  [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md): the hub, which this spec
  also calls "the server" (see [The hub](#the-hub)).

**No Prometheus requirement (operator, 2026-12-04, relayed by the selection-and-accounts
manager).** Agent Harbor must not require Prometheus. Everything this dashboard shows comes from
the hub and the proxies (the observations batch, the hub's stored limits, the proxy host's own
records); a metrics store such as Prometheus may be added to make a query faster or cheaper, never
as the only source of a value shown here. The exporter series the proxy publishes are for
operators who run one, and the analyses recorded below that read them are research, not a
dependency of a deployment.

## Implementation Status

| Component                                               | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Limit-window store and pure model (`ah-account-limits`) | ⚠     | AL1 implemented: `crates/ah-account-limits`, `AccountLimitStore`, migration `20261021000100_account_limits`, the legacy import at daemon start. The PostgreSQL legs of its tests have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Passive recording of proxy limit headers                | ⚠     | AL2 implemented: `ah_account_limits::headers` (shared with `classify_upstream_fault`), sink (a) in `llm-api-proxy` (base-URL and MITM paths), the inference fixture. The live check has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Read-only REST API and SSE                              | ⚠     | AL3 implemented: `/api/v1/account-limits` (list, one account, SSE) as an SDS5 data endpoint, cross-process change detection, the TypeScript client. The `just` recipe leg has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| CLI `ah credentials status` (read-only)                 | ⚠     | AL4 implemented: the table, `--json`, `--watch` (NDJSON with `--json`), `--provider`, `--agent`, `--sort` and the read-only offline fallback; its CLI tests pass against a daemon the command starts. The `just` recipe leg has not run yet. AL4b revised the display (credential badges, SESSION · 2FA, no PROVIDER column, "no data yet", the single-account view) and added `credential_summary`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| WebUI dashboard (read-only)                             | ⚠     | AL5 implemented: `/portal/account-limits` (view model, component, nav entry), live over SSE with a 60 s polling fallback, the sign-in notice, and the Electron GUI token for `/api/v1/account-limits*`; its unit and Playwright tests pass. The live check has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Credential expiry facts                                 | ⚠     | AL6 implemented: `ah_credentials::account_limits::facts` derives each account's facts from local metadata, and the daemon's server (`ah_rest_server::account_limits_facts`) keeps them current with `source = credential_metadata` (migration `20261021000200`). The `just` recipe leg has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Registry-backed `/credentials`                          | ⚠     | AL7 implemented: `RegistryCredentialsProvider` serves the registry from `GET /api/v1/credentials` with `limits_summary` (its reads are SDS5 data endpoints of the `account-limits` source), and the Credentials page links each account to its dashboard card; its REST, unit and Playwright tests pass. The `just` recipe leg has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Passive recording of the agents' usage-call bodies      | ⚠     | AL8 implemented: `ah_account_limits::bodies` (the three body parsers, which AL12 reuses), recording in the MITM paths with `source = proxy_body` (`record_account_usage_body` in `mitm.rs`), and the usage fixtures in `ah-cred-test-server`. The live step is pending                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Selection and wait-out read the store                   | ☐      | AL9                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Refresh scheduler in the daemon                         | ⚠     | AL10 implemented: `ah_rest_server::account_limits::scheduler` (opt-in, re-read every tick, adaptive jittered interval, `Retry-After` and backoff, the per-host cap, the signed-out stop), the collector framework in `ah-account-limits` with `anthropic.oauth_usage`, spawned by the daemon runtime only. The `just` recipe legs have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Manual refresh on REST, the CLI and the WebUI           | ⚠     | AL11 implemented (REST and CLI): `POST /api/v1/account-limits/{account_id}/refresh` and `/refresh` on the daemon's scheduler (`ah_rest_server::account_limits::manual`), the `refresh_started`/`refresh_finished` events, the cookie rule of Open Question 1 as Option A behind a constant, `ah credentials status --refresh` and the `refresh-usage` alias, `refreshAccountLimits` in the TypeScript client. AL11b implemented (WebUI): a Refresh button per card and "Refresh all" on the dashboard, with the outcome of `refresh_finished` and the `409` reason and end time in plain words. The live checks wait for a re-pin.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Provider API collectors                                 | ⚠     | AL12 (Claude) and AL12b (ChatGPT, Gemini) implemented: `anthropic.oauth_usage`, `openai_chatgpt.wham_usage` (with `ChatGPT-Account-Id`; `plan_type` is the plan) and `google_code_assist.retrieve_user_quota` (`loadCodeAssist`, then `retrieveUserQuota`; the tier is the plan), with their client headers, fixture scripting and never-refresh tests; a setup token is never sent (§ Provider sources). AL14 implemented `github_copilot.copilot_internal_user` (shape unconfirmed on the wire; `copilot_plan` is the plan; no token exchange) and `openrouter.key`, both serving OpenCode accounts, and the coverage table (`ah_account_limits::coverage`, § Coverage). The live checks wait for a re-pin. AL20 implemented `deepseek.balance` and `moonshot.balance` (documented balances; `credits` windows in the stated currency) and `zai.quota_limit` (`rolling_5h` and `weekly`; shape unconfirmed on the wire; the plan from the body), serving OpenCode accounts' `deepseek`, `moonshotai` and `zai-coding-plan` keys; no source is left planned in the coverage table. Its live step waits for a re-pin |
| Browser collectors                                      | ⚠     | Claude (DOM) exists but is unverified; AL13 reworks it. The Gemini browser source was removed by AL12b: its request shape was not served by the provider, and Gemini is read by the Code Assist collector                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Observation ingest endpoint and proxy buffer sink       | ⚠     | AL15 implemented (pulled ahead for AL2c): `POST /api/v1/account-limits/observations:batch` and sink (b) (`IngestBufferSink`); sandboxed launches record through it (AL2c). The `just` recipe leg and the live check have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Server sync (workstation daemons)                       | ⚠     | AL16 implemented: the device daemon's sync worker (`ah_rest_server::account_limits::sync`, started by `ah-cli`'s `daemon::account_limits_sync`) pushes in `local_seq` order, applies each acknowledged skew to its own rows and re-merges them, and pulls `GET /api/v1/account-limits/sync/windows`; a named per-client API key binds the device id it names (migration `20261025000300`); `sync_status` in the list, the SSE stream, the CLI note and the WebUI line. The review added the `local_seq_conflict` answer and renumbering, one device per named key (migration `20261025000400`) and the refreshed rows. The live step on the operator's server and workstation is pending                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Executor and remote-proxy reporting                     | ⚠     | AL17 implemented: an enrolled executor reports its observations as `ReportAccountLimitObservations` control messages over its SVID-authenticated QUIC connection (`ah_executor_control_proto::account_limits`; the push-only sync worker of `ah server enrollment-agent`; the gateway answers through `ah_rest_server::enrollment::account_limits`), stored under `executor:<executor id>`; `serve-remote` reports every proxied response's windows as sink (c) with its service token (`account-limits:write`, `ah servers proxy service-token mint --scope`), stored under `proxy:<service token id>`, and renumbers after a `409 local_seq_conflict`. The `just` recipe leg and the live steps have not run yet.                                                                                                                                                                                                                                                                                                                                                                                                  |
| History retention tiers, history route, `--history`     | ⚠     | AL18 implemented: `AccountLimitStore::prune_history` (48 h full, the last row of each UTC hour to 30 d, of each UTC day to 180 d; never a row a latest row was set from, a device's highest `local_seq` or an own row no sync server has acknowledged) on an hourly timer of every open server (`ah_rest_server::account_limits::retention`), `GET /api/v1/account-limits/{account_id}/history`, `getAccountLimitHistory` and `ah credentials status <account> --history <WINDOW> --since <dur>`. The just-recipe legs wait on the snapshot daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Agent screens (the agents' own usage screens)           | ⚠     | AL19 implemented: `ah_account_limits::{variants, screens}` (the variant framework, the pure parsers and the collection-mode allow-lists), `raw-tls-mitm-launch --collection-mode`, the `agent_screen` collector in the daemon (off by default: `agent-screen-enabled`), `refused_requests` in the collector state, the fixture agent `mock-agent-usage`. The `just` recipe legs and the live step have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Agent limit messages (passive agent output)             | ⚠     | AL19b implemented: `ah_account_limits::text` (per-agent, per-version patterns from the Claude Code 2.1.300 bundle and the Codex and Gemini CLI sources, registered as the `*_limit_message` surfaces) and the device daemon's session output subscriber `AgentLimitMessageObserver` (`ah_rest_server::account_limits::agent_output`), which records a `limited` window for the account the session ledger shows at the line's time. The `just` recipe leg and the live step have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Variant recognition in the fallback and body parsers    | ⚠     | AL24 implemented: every usage body (five, and the Code Assist collector's `loadCodeAssist` answer), agent screen and browser page reads through `ah_account_limits::variants`; `last_variant` in the collector state, REST `collectors[]` and `ah credentials status <account>`; the browser runtime answers `unknown_variant` for a JSON lookup of an unknown shape; the page surfaces registered. The `just` recipe leg and the live step have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Opt-in breakage telemetry (client wiring)               | ⚠     | AL22 implemented against the client of [Breakage-Ingestion-API.md](Breakage-Ingestion-API.md) (BI5, BI5b): drift detail in every parser, the scheduler into the daemon outbox, the host capture wrapper over the outbox route; the live step is pending                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Fallback exercise                                       | ⚠     | AL23 implemented: `[credentials.account-limits.fallback-exercise]` (`device-class`, `ratio` through the policy floor, `max-per-day`); one seeded Bernoulli draw per successful scheduled refresh, the least recently exercised fallback, its reading compared (`ah_account_limits::exercise::compare`) and discarded; the exercise columns in the collector state, REST `collectors[]`, `ah credentials status <account>` and the WebUI note. The `just` recipe leg and the live step have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Staleness-triggered refresh and the setup-token probe   | ⚠     | AL25 (AL-AUTO-REFRESH) implemented: a stale window triggers a refresh through the account's quota-free path with no flag (`auto-refresh`); `anthropic.unified_probe` reads a Claude setup-token account's unified headers from one bounded probe, unattended only where `[credentials.account-limits.probe]` allows it and on `--refresh` always, throttled per account; `refreshing` in REST, the CLI and the WebUI card. The live step is pending                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Fallback chain, refresh record and live WebUI refresh   | ⚠     | AL26 (AL-FALLBACK-TELEMETRY) implemented: an active refresh (a stale turn or an operator's) passes a failed path (transport, throttle, drift) on to the next, in the order usage API, browser page, agent screen, probe (`active_paths`), under every path's own standing, pacing, per-host cap and the probe's bounds; each turn that called a path is recorded in memory as the account's `last_refresh` and `last_fallback` (REST, the SSE `snapshot` and `refresh_recorded`, the view model and the card's line); a fallback the primary's failure caused is handed to `SchedulerBreakage::observe_fallback_taken`, which builds nothing while `REPORT_FALLBACK_TAKEN` is off (no report class); the WebUI marks every refresh live from `refresh_started` and `refresh_finished` and never POSTs one on its own; the long-running proxy's prepared sessions report breakage over the outbox route. The just-recipe leg and the NEEDS-LIVE step remain.                                                                                                                                                          |
| Banked resets (Codex count, Claude availability)        | ⚠     | AL27 (AL-RESET-CREDITS) implemented: the bankable resets of an account, read passively from the usage bodies the proxy and the provider-API collectors already see (Codex `rate_limit_reset_credits.available_count`; Claude `juniper_tide` / `cedar_ember`, unconfirmed U), stored as the `credits` / `reset_credits` row, served as `reset_credits` (REST, SSE), the CLI OTHER note and the WebUI card and view-model field `bankableResets`. CLD-M10 (AL-AREQ17) implemented: Claude's grants are read by the cloud launcher with the full login (`?cedar_ember=1`), and the banked-expiry row (`reset_credits_expiry`) is served as `banked_count` / `expires_at_ms` and shown as `<n> banked · expires <time>`; live confirmation pending. No collector or proxy request is added; no claim, list or reserve opt-in is ever sent from here. See [Banked resets](#banked-resets).                                                                                                                                                                                                                                |
| Dense table and the 5h underutilization sort            | ⚠     | AL28 (AL-WEBUI-SORT with AL-WEBUI-DENSE) implemented: `ah_account_limits::pacing` (the score, the ideal-burn marker, the nearest reset; shared vectors with the view model), `pacing` and `created_at_ms` on every REST account (OpenAPI regenerated), the WebUI sort control (default 5h underutilization; nearest reset, alphabetical, account age, availability, provider; kept in `localStorage`) and the dense one-row-per-account table with bars, markers, compact resets, the bankable column, liveness and a single-open accordion; its unit, component and REST tests pass. The `just` recipe leg and the visual check have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| WebUI polish, the ETA to a limit, "Refresh all" per row | ⚠     | AL44 (AL-WEBUI-POLISH, operator request 2026-10-30) implemented: `ah_account_limits::limit_eta` / `limit_etas` beside `pacing`, served as `limit_eta`; the WebUI's provider icons, the "Resets" column, no percentages beside the bars, the ETA under each bar, friendly local times and the table restyle; an accepted manual refresh waits for the per-host cap instead of ending `host_cap`, the merge rule's idle instance lets an idle reading replace a rolled-over row, and every account "Refresh all" does not refresh says why in its row. The addendum of 2026-11-02 makes the dense table the one adaptive layout of every data state ([One adaptive layout](#one-adaptive-layout-operator-principle-2026-11-02)). Open: the NEEDS-LIVE checks (the element the operator questioned is decided, Open Question 23, and changed by AL51)                                                                                                                                                                                                                                                                   |
| Electron menu entry and notifications                   | ⚠     | AL21 implemented: "Account limits" in the application menu and the Tier-1 tray (`agent-harbor://account-limits`), and optional notifications for pinned accounts (`gui.accountLimitsNotifications`, `gui.pinnedAccounts`, off by default) from the SSE stream, debounced; its unit and Electron tests pass. The live check has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Hub view completeness (facts, roster, device status)    | ⚠     | AL39 implemented (operator decision 2026-10-30): the batch's `facts`, `roster` and `device_status` and the acknowledgement's `accepted` (`hub_partial` against an older hub), executor facts, push on every local write (debounced 250 ms), the hub's tables (migration `20261031000100_account_limit_hub_view`), its roster-union listing and `device_id` on device-local fields, `device_status_updated`. The `just` recipe leg and the live steps have not run yet. See [Push: every collection point to the hub](#push-every-collection-point-to-the-hub)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Hub-view reader, daemon relay and the local fallback    | ⚠     | AL40 implemented: `crates/ah-account-limits-hub` (`HubViewReader` with `list`, `account`, `history` and `events`, the `LocalCopy` trait, answers that are `Viewed` values and so always carry their `view`, the per-hub outage state with a background re-probe 1 s doubling to 30 s, `hub-timeout` per request, 45 s of stream silence as a timeout, the 8 MiB answer bound, `own_device` past `fallback-max-age`); the device daemon's relay of the four read routes (`ah_rest_server::account_limits::relay`: its own catalog credential, the typed query re-encoded, `?view=local` kept local, one upstream stream per distinct query fanned out, its own refresh and sync events merged in); the `view` object on the list, the one-account and history answers and the `snapshot`, and the `view` and `refresh_pushed` events; a hub marks its own answers `{origin: hub, as_of_ms}`; `credentials.account-limits.hub-timeout` and `fallback-max-age`. The just-recipe leg and the NEEDS-LIVE steps are pending. See [As implemented (AL40)](#as-implemented-al40)                                             |
| WebUI and Electron on the hub view                      | ⚠     | AL41 implemented: the view model's `toViewLine` (a quiet line for `hub` and `local_only`, a warning banner for `local_fallback` and `local` naming the hub and the copy's time), `applyView`, `applyDeviceStatus` (the named accounts re-read) and `applyRefreshPushed`; the page's `role="status"` view region, the AL16 line only while this device's push fails, refresh lines naming the device, a Refresh outcome that waits for `refresh_pushed`; the Electron notifier treating the snapshot after an origin change, and a reconnected stream's first, as a baseline. See [As implemented (AL41)](#as-implemented-al41). The `just` legs and the live steps have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| CLI `ah account-limits` on the hub view                 | ⚠     | AL42 implemented: `ah account-limits` and `ah credentials status` read the hub through `HubViewReader` (`ah_cli::credentials::hub_view`: the `--hub`, `--local`, `--no-fallback` and `--hub-timeout` options, the CLI's local copy over a running daemon's `?view=local` routes or the database read-only, the view line, exit statuses 0 to 4), `ah account-limits`'s dense table in the WebUI's columns and orders (`credentials::dense_table`), `--watch` over the reader's stream; [As implemented (AL42)](#as-implemented-al42). Its tests pass; the `just` recipe leg and the live check have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| TUI limits page                                         | ⚠     | AL43 implemented: the page `ah_tui::account_limits` (Model, ViewModel, View) reachable from the "Limits" header button and `keys:open-account-limits` (`F7`), its `AccountLimitsApi` over the hub-view reader `ah account-limits` uses (`HubAccountLimitsApi`, `hub_view::display_reader`), the stream applied in place, the WebUI dense table with the rules shared through `ah_account_limits_hub::dense`, the view line, the sort kept in `tui-state.toml`; [As implemented (AL43)](#as-implemented-al43). Its tests pass; the `just` recipe leg and the live check have not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Depleted groups and the by-provider order               | ⚠     | AL45 (operator request 2026-11-02) implemented: within the depleted accounts, weekly-depleted first by the weekly reset (none last), then 5h-depleted by the 5-hour reset, in the default order; by provider, each provider's weekly-depleted, then 5h-depleted, then the rest by weekly remaining share descending (`ah_account_limits::depletion_key`, `depleted_order`, `provider_member_order`; `dense::sort_accounts` for the CLI, the TUI and REST `sort=provider`; the WebUI view model; shared `order_vectors.json`). See [Pacing and the underutilization score](#pacing-and-the-underutilization-score). The `just` legs and the live check have not run yet; the operator confirmed the manager's reading on 2026-11-04 (Open Question 24)                                                                                                                                                                                                                                                                                                                                                                |
| Electron deep link and top-bar entry                    | ⚠     | AL46 implemented: `agent-harbor://account-limits` opens the dashboard whether the app is running or not (a launch link waits for the first WebUI page instead of being replaced by it, `electron-app/src/main/deep-link-navigation.ts`), on the launch command line, a second instance's argv and macOS `open-url`; the tasks view's top bar has a data-driven "Portal" group holding "Account limits". See [As implemented (AL46)](#as-implemented-al46). Its unit and Electron tests pass; the live check has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Every portal page from the home screen                  | ⚠     | AL47 implemented (operator request 2026-11-02; app-wide navigation done in this campaign, which keeps it by the operator's decision of 2026-11-04): the tasks view's top bar has a "Portal pages" menu listing every portal page the portal sidebar shows for the deployment, derived from the one nav registry; see [WebUI-PRD.md § Portal navigation from the home screen](WebUI-PRD.md#portal-navigation-from-the-home-screen). Its unit and Playwright tests pass; the live check has not run yet                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| Accounts with no 5-hour limit                           | ⚠     | AL48 (operator 2026-11-03, from the Anthropic announcement of 2026-10-30) implemented: the 5-hour-limit marker rows (`ah_account_limits::five_hour_limit`), signal (a) in the usage-body parser and signal (b) in the claude.ai DOM capture, the served `five_hour_limit` and `plan` (REST, SSE), the weekly-only binding in `pacing_with`, `limit_etas_with` and `depletion_key_with` with shared vectors, and the "No 5h cap" cell on the WebUI, the TUI and the CLI. NEEDS-LIVE and Open Question 25 pending; see [Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Hub named by several addresses                          | ⚠     | AL49 implemented (the manager's promise to Self-Hosted-Fleet §3.10's author, 2026-11-03): the hub-view reader, the daemon's relay, the CLI and the TUI read a hub whose `[servers.<name>]` entry carries `fallback_urls` through the `ah-config-types` resolver (`ah_account_limits_hub::HubAddresses`, `RestHubTransport`), under each read's `hub-timeout`; the AL16 sync worker pushes and pulls the same way; `RestClient::get_response_via` and `send_with_headers_via` confine every request to the entry's validated origins; `view.reason` gains `all_addresses_unreachable` and `all_addresses_timeout` (§ As implemented (AL49)). The `just` recipe legs and the live check have not run.                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Usage JSON with only `limits[]`                         | ⚠     | AL50 (operator 2026-11-04) implemented: the Anthropic body variant `v2` and the page variant `claude_json_v2` read a body with neither `five_hour` nor `seven_day` through `limits[]`; an empty `limits[]` is "no subscription windows" (run `ok`, no row, the CLI says so), an unknown `kind` is skipped, and `anthropic_five_hour_verdict` reads absent only from the weekly window `seven_day` yielded. The breakage registry lists the two variant ids (appended with AL50). **U** until its live capture.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| A rolled-over window shows its reset time only          | ⚠     | AL51 (Open Question 23, Option B, operator 2026-11-04) implemented: "reset at HH:MM" with no share and no bar on the WebUI, the TUI, `ah account-limits` and `ah credentials status` (`dense::BarCell::RolledOver`, the view model's `kind: 'reset'` bar); the availability and the orders keep the presumed 0. Its tests, the browser e2e test included, pass; the live check has not run                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Selection reads an absent 5-hour limit (AL48-SEL)       | ⚠     | AL52 (operator 2026-11-04), implemented 2026-11-05: rule AL48-SEL in `ah-credentials` selection (`score_account`, `five_hour_risk`, the held-limit rule) and `ah accounts rotate` (`no 5h cap`); rows 2 and 3 of its decision table await the operator and are not built, and the entitlement leg waits for rule 0's code.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Refresh on view                                         | ☐      | AL53 (AL-AREQ14, operator 2026-11-04; spacing proposed for Open Question 26, which is open), planned: the WebUI and the TUI ask their device's daemon to refresh the no-data, rolled-over and stale rows once per page open (`POST /api/v1/account-limits/refresh:view`, trigger `view`, the stale turn's bounds, `view-refresh-after` 2 minutes), after the table is drawn. See [Refresh on view](#refresh-on-view-al53-planned)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Numeric usage coloured by severity                      | ☐      | AL54 (AL-AREQ15, operator 2026-11-04; Open Questions 27 and 28 open), planned: the 5h and weekly cells print the share coloured by `usage_severity` (75 % amber, 90 % red) with the pace word beside it, and no bar on any surface; supersedes AL44's bars and its "no percentages". See [Numeric usage coloured by severity](#numeric-usage-coloured-by-severity-al54-planned)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| Dead accounts                                           | ☐      | AL55 (AL-AREQ16, operator 2026-11-04; device side only, scoped 2026-11-05; Open Questions 29 and 30 open), planned: the surfaces classify `retired` (local views only) and `expired` / `signed_out` for 7 days, and show them in a collapsed "Dead accounts (N)" group with a "Dead" filter and, on the CLI, a footer, `--dead` and `--all`. Accounts no device holds stay listed. See [Dead accounts](#dead-accounts-al55-planned)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| A late answer never hides a limit                       | ☐      | AL57, planned: each `proxy_header` reading carries `request_elapsed_ms`, and the merge key orders a reading that is not live limited by when its request was sent, so the answer to a request in flight when a limit was reached does not replace the limited row; § Availability counts a rolled-over window as no evidence of freshness. See [Merge rule](#multi-device-synchronization) and [Availability](#availability)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Accounts without a usable credential                    | ☐      | AL55-hub (Proposed, not approved; owner hub-auth; reworked 2026-11-21 to the operator's steer; code waits on spec approval): each vault account's credential health (`usable`, `renewable`, `no_usable_credential`) on the hub's reads, a level-triggered inbox alert while an account has no usable credential, and the listing taken from the vault. See [AL55-hub](#al55-hub-accounts-without-a-usable-credential)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |

## Goals `[status:proposed]`

These are the operator's goals as stated on 2026-10-21, condensed by the
planning agent. They become authoritative requirements once the developer
confirms them.

### AL-AREQ1: Every account's limit state and reset time in one view

For every account in the credential registry, across all providers and
several accounts per provider, the operator sees the current usage-limit
state of each window the provider enforces, and when each window resets.
Rationale: the operator decides which account to use, and when to wait,
from this information. Observed: the dashboard lists each registry account
with one meter per window and a reset time, or says explicitly that the
provider exposes no limit source.

**Problems only (operator, 2026-12-04, relayed by the selection-and-accounts
manager).** Beyond those meters and reset times, the account listing shows
something about an account only when there is a problem with it, and then
says as specifically as it can what the problem is, for example which window refused or
gated the account and until when, which credential has expired or fails and
since when, which source has stopped reporting. An account with nothing wrong
carries no status annotation: no "ok" badge, no admission or selection
decision, no headroom figure. The full per-account decision detail is an
optional rendering the user turns on (EWS15 of
[2026-11-14-Expiry-Weighted-Selection.milestones.org](../milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org)),
never the default. Every number a problem line shows is copied from the record
that decided it (`MAS-CON1`), never recomputed by the display.

### AL-AREQ2: Every account's credential expiry in the same view

For every account the operator sees when its credentials expire: soft
credentials (session cookies, OAuth access and refresh tokens, long-lived
issued tokens) and the state of enrolled hard credentials (factors). Plan
tier and last verification are shown too. Rationale: an expired credential
makes the limit state irrelevant, and expiry is planned for in the same
glance. Observed: the dashboard shows each known expiry with a severity,
and "unknown" where the expiry cannot be known.

### AL-AREQ3: Kept current by Agent Harbor without operator action

Once enabled, Agent Harbor refreshes the data periodically by itself,
through whatever means work for each provider (recorded headers, provider
APIs, browser automation). The operator does not run a command to refresh
it. Rationale: stale limit data is worse than none, because it misleads
selection and the operator. Observed: with refresh enabled and no operator
action, the observed time of each window advances while the daemon runs.

### AL-AREQ4: Queryable through REST, the CLI, the TUI, the WebUI and the Electron app

The same data is available through the REST API, the `ah` CLI, the `ah tui`
dashboard, the WebUI and the Electron app. Rationale: agents and scripts
consume REST and the CLI; the operator reads the TUI, the WebUI and the
desktop app. Observed: the five surfaces show the same values for the same
account at the same moment, on any device, because each reads them from the
hub.

Amended 2026-10-30 (operator decision; see
[Hub as the source of truth](#hub-as-the-source-of-truth)): the TUI joins
the surfaces, and "the same values at the same moment" now holds across
devices, not only on one device.

### AL-AREQ5: Observations from every device reach one place

Usage observed at any collection point of the operator (each device daemon,
each fleet executor, the remote LLM proxy) is pushed to the operator's
**hub**, their self-hosted Agent Harbor server, and merged there. The hub is
the source of truth: every display surface pulls the fleet-wide view from
it. When the hub cannot be reached, a surface shows the device's local
copy, marked as such with its time, and never as the hub's view.
Rationale: an account used on executor A changes what the workstation should
choose, and two surfaces that read two different copies disagree. Observed:
a usage spike recorded on an executor appears on the workstation's
dashboard, CLI and TUI; with the hub stopped, each of them says that it
shows the local copy and as of when.

Amended 2026-10-30 (operator decision): it said that every device shows the
merged state it last pulled, and its own last known state offline. The
operator accepted the cost of the new wording: there is no purely offline
fleet view, and a display read costs a round trip to the hub.

### AL-AREQ6: No secret on any surface

No token, cookie, password, factor seed or code ever appears in a
dashboard surface, its API responses, its logs or its synchronization
traffic. Rationale: the dashboard is a read path
([SDS-AREQ7](Sensitive-Data-Sources.md#sds-areq7-credentials-are-masked-in-responses-on-every-surface),
[SDS-AREQ12](Sensitive-Data-Sources.md#sds-areq12-whatever-the-ui-displays-is-assumed-to-be-extracted)).
Observed: tests scan every response and synchronization payload for seeded
secret byte strings and find none.

### AL-AREQ7: Refreshing never logs in and never prompts

A refresh never starts a login, never prompts the operator and never opens a
visible window. An account that is signed out, or whose credential is
invalid, is reported as such. Rationale: unattended login attempts trigger
provider anti-abuse measures and interrupt the operator. Interactive
re-authentication remains the job of
[Credential-Automation.md](Credential-Automation.md). Observed: against a
fixture that answers with a login page or a 401, the account is shown as
signed out and no login flow runs.

### AL-AREQ8: Non-goal: changing the selection policy or spending resets

This initiative does not change the scoring policy of
`SelectionStrategy::Auto`, and it does not spend usage-limit resets. It
only gives the policy and the M11 planner per-window inputs in place of the
merged snapshot. Rationale: those policies have their own specs and
evidence. Observed: the selection tests keep passing with the same weights.
Their fixtures change, because they set `telemetry.rate_limits` directly
(`crates/ah-credentials/src/selection.rs` test module, about lines
1131-1243). AL9 rewrites those fixtures to seed per-window values through
`LimitSnapshotSource`, and keeps every expected score and weight.

**Exception (operator, 2026-11-04): AL48-SEL.** The operator decided that
this campaign implements the AL48 selection note as milestone AL52: rule
AL48-SEL of [Credentials-Management.md § AL48-SEL](Credentials-Management.md#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52)
(implemented by AL52, 2026-11-05, except the proposed rows of its decision table). It changes what selection reads for an account whose 5-hour
limit is `absent`, and nothing else; the rest of this non-goal stands.

Reading a window's unused share from its `used_percent` when it reports no
counts is an input, not a change of policy. The selection formulas and
weights are defined over fractions
([Credentials-Management.md](Credentials-Management.md) § Multi-Account
Selection Policy), and counts take precedence. So every reading that
carries counts scores as before
(`test_al9_rewritten_fixtures_keep_their_scores`), and a percent-only
window, which gave the policy no input before, now feeds `weekly_pressure`
and `five_hour_risk` (`test_percent_only_windows_rank_accounts`). Most
provider windows report only a percentage. The M11 planner's at-limit test
decides when a reset is spent, so it still requires counts.

🚧 Proposed, not part of this initiative: a model-aware reserve planner would read per-model
windows, plan tiers and usage bodies from this store
([Credentials-Management.md § Model Access and Reserve Planning](Credentials-Management.md#model-access-and-reserve-planning),
`MAS-AREQ1`..`MAS-AREQ5`); the 5-hour admission stage would read the account-wide `rolling_5h`
window and its age, and the horizon terms the `weekly` window. Its open questions for this campaign
(per-session burn labels, window-open semantics, denied attempts, announced resets, planned-work
and backlog inputs) are listed there under "Data contract questions for account-limits".

🚧 Proposed, not part of this initiative: entitlement gating (`MAS-AREQ6`,
[Credentials-Management.md § Entitlement gating](Credentials-Management.md#mas-entitlement)) asks this
store to keep, per account, the plan label with its `as_of_ms`, `read_at_ms` and `source`, to re-read
it on every token refresh and on a schedule (also for accounts that are never selected), and to show
the exclusion reason in `ah credentials status` and the WebUI. It extends the `plan_tier` below and
changes no existing field; questions 33 to 47 of the data contract list what it needs. Selection
behavior stays outside AL-AREQ8.

🚧 Proposed, not part of this initiative, pending operator: banked reset credits of Codex
([Credentials-Management.md § Banked reset credits](Credentials-Management.md#mas-reset-credits)) ask this
store to keep, per Codex account, the `available_count` that the usage body already carries (defect D2: the
parsers never read it) and, after an operator decision, the list read with per-credit status and expiry,
each with its own `as_of_ms`; to read them as a passive reader (no reserve header, no consume call; the
claim is the planner's action, outside this campaign, `AL-AREQ8` stands); and, as a **proposed extension of
the display**, to show "N banked resets (next expires in 3 d, as of 20 min ago)" next to the account's
limit state in `ah credentials status` and the WebUI. It extends the `available_resets` and
`reset_expiries` fields below and changes no existing one; questions 48 to 57 of the data contract list
what it needs.

The read and display part is milestone AL27 ([Banked resets](#banked-resets)), for Codex and, from
the Claude Code bundle (unconfirmed), for Claude: the count and its `as_of_ms` are stored per
account and shown; the list read (OD-33), the claim and the reserve opt-in stay out of this store,
and the selection snapshot keeps `available_resets` at 0, so AL-AREQ8 stands. Claude's resets are
claimed by the cloud launcher under CLD-AREQ17 (milestone CLD-M11), from a reading it makes at claim
time; this store only shows their expiry (AL-AREQ17).

The operator added the next three goals on 2026-10-23, when the follow-ups
of the Claude manual-refresh path were scheduled. None of them delays the
first visible limits (AL1-AL12).

### AL-AREQ9: A provider change is detected early and never produces a guessed reading

Every collection path recognises the shapes it knows, and fails visibly on
any other. A fallback path that is rarely needed is still checked often
enough that its breakage is known before the primary path fails. Rationale:
a fallback that has silently broken is discovered only on the day it is
needed, and a reading guessed from an unknown page or screen misleads
selection and the operator more than no reading does. Observed: a fixture
of an unknown variant yields "collector needs update" and no window; with
the exercise ratio at 1, a broken fallback is reported while the primary
path still succeeds.

### AL-AREQ10: Breakage reaches the maintainers when the operator opts in

When the operator has opted in, a collector's breakage (on the proxy's
header and body parsers, the provider API collectors, and the browser and
agent-screen fallbacks) is reported to the Agent Harbor maintainers, with
the field and shape deltas and the variant that matched, and never a body,
a screen, a value or an identifier. Rationale: a provider change breaks
every installation at once, and one operator filing it by hand is slow.
The privacy rules are those of the
[Breakage Ingestion API](Breakage-Ingestion-API.md) (BI-AREQ2, BI-AREQ3).
Observed: with reporting on, a drifted fixture on each path yields one
validated report; with it off, nothing leaves the device.

### AL-AREQ11: Collecting limits spends no model quota

No collector sends an inference request: reading a limit never consumes
the limit it reads. Rationale: an operator near a limit reads the
dashboard to decide whether to keep working, and a reading that costs
quota defeats it. This holds for the fallbacks that start an agent
process, which are guarded so that an inference request cannot reach the
provider (see [Rank 3, active: the agents' own usage screens](#rank-3-active-the-agents-own-usage-screens)).
Observed: the fixture provider's inference endpoints count zero calls
across every collector test, and the operator's windows do not move across
repeated fallback collections.

**The one exception: the setup-token probe (AL25, operator decision of
2026-10-25, Open Question 7 Option B).** A Claude account that holds only a
setup token has no quota-free source, so its only active path is a probe
that sends one minimal inference request and reads the limit headers of the
answer ([Staleness-triggered refresh](#staleness-triggered-refresh-and-the-setup-token-probe)).
It spends quota, so it is bounded and the operator controls it: one request
of at most one output token, only for setup-token Claude accounts, never
for an account the operator opted out, at most once per account per
`probe.min-interval`, unattended only where `probe.enabled` resolves true
(off by default on a production device) and at most `probe.max-per-day`
unattended probes per device. A repository's configuration cannot raise any
of these. Every other collector keeps AL-AREQ11 as stated, and every test
that names it still counts zero inference calls for them.

**The second exception: the organization-refusal re-check (RLP-AREQ7,
operator decision of 2026-11-08).** The remote proxy re-checks an account
its provider refuses with one minimal inference request per interval
([Remote-LLM-Proxy-Account-Selection.md § Tracking a refusal to its resolution](Remote-LLM-Proxy-Account-Selection.md#tracking-a-refusal-to-its-resolution)).
It is not a collector and reads no limit; it spends quota only on the one
check that finds the access restored.

<a id="al-areq12"></a>

### AL-AREQ12: What each plan is worth, from the operator's own traffic

(Operator, 2026-11-04; scope and surfaces decided by the operator on
2026-11-23.) For every subscription plan among the operator's accounts, Agent
Harbor states what a month of the plan is worth in API-equivalent dollars,
beside its price, with one row per plan, model class and speed mode that has
window observations or a prior: `opus` and `sonnet` on Claude plans, the fast
mode where it meters differently from the standard one, and the Codex and
Gemini plans where priors exist and the account's plan tier maps to them. A
class or mode with neither is left out. Each row gives the estimate, its basis
(`prior`, `blended` or `measured`), its interval, the number of window
observations behind it, whether its plan-tier mapping is assumed, and, on a
`prior` row whose prior could not be rescaled to the account's cache mix (no
meter weights recorded for its provider's window under a hypothesis the
fleet's data support, no cache share on its prior row, or no served request
of the series), that it is `unrescaled`
([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost),
"Mix rescale").
Rationale: with all the operator's usage through Agent Harbor, the proxy
measures what each plan delivers. Observed: `GET
/api/v1/account-limits/plan-worth` and `ah account-limits plan-worth` list
each priced series with its estimate, and the estimate of a series with fresh
traffic moves from its prior toward the measurement. Plan worth is published
outside the self-hosted WebUI, which has no plans view.

<a id="al-areq13"></a>

### AL-AREQ13: Runway to rotation from the fleet's burn rate

(Operator, 2026-11-04.) For each account and window the dashboard and the
session viewer
([Session-Viewer-Status-Bar.md § SVSB-AREQ7](Session-Viewer-Status-Bar.md#svsb-areq7))
state how long until the account needs rotating, at the rate the whole fleet
is using it now. Rationale: the operator anticipates rotations and rotates
early when it suits them. Observed: the runway shortens when another device's
session starts on the same account.

The operator added the next three goals on 2026-11-04. Milestones AL53,
AL54 and AL55 plan them, and AL55-hub (Proposed, owner hub-auth; code
waits on spec approval; reworked 2026-11-21, see its conflict with AL-AREQ16) plans the hub side of AL-AREQ16; each is ☐ planned, and the
design sections they point to say what is built today and what changes.

### AL-AREQ14: Opening the dashboard refreshes what is stale, without waiting for it

When the WebUI page or the TUI limits page opens, Agent Harbor refreshes the
accounts that show no current reading: accounts with no reading yet, and
accounts whose reading is stale or rolled over. The table is drawn at once
with what is known, and each such row updates on its own when its refreshed
data arrives. No row and no part of the table waits for a refresh. The
operator's words: "auto-refresh state/no-data rows when the page loads, but
render the table immediately and update each row async as data arrives —
never block the table on the refresh". Rationale: an account onboarded
moments ago should show its limits when the operator opens the page, not a
"no data yet" row until the next unattended turn; and a page that waited on
provider calls would be slower than the stale data it replaces. Observed:
with a refresh that never answers, the rows are drawn; a freshly added
account's row turns from "no data yet" through "Refreshing…" to its reading
without a reload; two open pages cost one refresh per account. Design:
[Refresh on view](#refresh-on-view-al53-planned).

### AL-AREQ15: Usage is shown as a number coloured by severity

The 5-hour and weekly cells show the share consumed as a number ("42%")
coloured by severity: green, then amber, then red as it crosses fixed
thresholds. This holds on the WebUI, the TUI and `ah credentials status`
(and `ah account-limits`, which shares the terminal rules). The cells show
numbers only: no surface draws a usage bar, and there is no toggle to bring
one back (Open Question 28, which is open). The
pace the bar carried is said in words beside the number. Colour is never
the only signal, it keeps its contrast in the light and dark themes, and a
terminal without colour, `NO_COLOR` or output that is not a terminal still
shows every number. The operator's words: "the usage bars are hard to
read; show the %-consumed as a numeric value color-coded by severity
(green->amber->red by threshold) for both the 5h and weekly columns". This
supersedes AL44's bars and the part of AL44 that removed the printed
percentage. Rationale: a number is read at a glance and compared across
rows; a bar's length is not. Observed: each surface prints `42%` in the 5h
and weekly cells, in the severity colour of the shared thresholds, with no
bar; the same reading has the same colour on every surface. Design:
[Numeric usage coloured by severity](#numeric-usage-coloured-by-severity-al54-planned).

### AL-AREQ16: Dead accounts do not clutter the listing

By default the dashboard separates **dead** accounts from the real listing:
accounts that are retired, or whose credential has been expired or signed
out for 7 days. They are collapsed into one group with a count, and a
"Dead" filter shows them; the CLI counts them in a one-line footer. The operator scoped AL55 to the device side on 2026-11-05. The shape of the group is Open Question 29, and the dead-after and retired rules are Open Question 30; both are open, and this section drafts them as proposed: accounts that no device holds stay listed
as today, and the hub-side work (each entry's registry status, holders on
the hub's reads, a reversible forget of an entry no device holds) is
AL55-hub, owned by hub-auth since 2026-11-08. The operator's
words: "The dashboard should
by default HIDE or clearly separate dead accounts
(expired/signed-out/no-holder/retired), so test-pollution and dead entries
do not clutter the real listing; add a filter or a purge path. Spec-first;
coordinate the orphan-cleanup side with the hub owner." Rationale: test
entries and dead logins push the accounts the operator can use off the
first screen. Observed (AL55): an account signed out on every device that
reported it for more than a week, with no reading since, is not in the main
table but counted in a collapsed "Dead accounts" group, and a fresh sign-in
brings it back at once. Observed once AL55-hub lands: an account whose only
holder stopped pushing weeks ago is in the group too, and forgetting it
removes it from the hub's listing until a device names it again. Design:
[Dead accounts](#dead-accounts-al55-planned).

### AL-AREQ17: Banked resets with expiry

For every Claude account with a full login, the dashboard shows the resets
it has banked, what they clear, whether one is usable now, and when the
soonest expires. Rationale: the expiry drives the cloud launcher's draining
and claiming ([Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md)
CLD-AREQ10 and CLD-AREQ17). Observed: `ah account-limits` shows
`<n> banked · expires <time>` under RESETS, never `—`, for an account with a
full login that has been read. Design: [Banked resets](#banked-resets),
milestone CLD-M10.

## Current state

What exists today, verified on `agents` @ `c7326da697`:

- **Types.** `RateLimitInfo` (`crates/ah-credentials/src/types.rs`) has
  these fields: `requests_used`, `requests_limit`, `requests_remaining`,
  `reset_at`, `window_seconds`, `observed_at`, `usage_percent`,
  `available_resets` and `reset_expiries`.
  - `UsageRecord` (same file) adds `messages_used`, `messages_limit`,
    `model_breakdown`, `provider`, `tier` and `metadata`.
  - `HealthTelemetry` holds `last_verified`, `last_verify_result`,
    `consecutive_failures`, `next_verify_after`, `rate_limits`, `expires_at`,
    `plan_tier` and `verify_notes`.
- **One snapshot per account.** `Account.telemetry.rate_limits` is a single
  `Option<RateLimitInfo>`, saved in `accounts.toml` by `save_registry`
  (`storage.rs`). `record_usage_observation` converts a `UsageRecord` into it
  and drops `model_breakdown` and `metadata`.
  - The Claude collector sums used and limit across all meters, takes the
    largest window, and takes the first meter's reset. So the 5-hour and
    weekly windows are merged. AL9 fixed this: the runtime reports one
    window per meter (`UsageRecord::windows`), and each is recorded as its
    own store observation.
  - `LimitWindow::{FiveHour, SevenDay, Other}` exists, but only transiently
    inside `limit_reset.rs`.
- **Collection.**
  - **The command.** `ah credentials refresh-usage`
    (`crates/ah-cli/src/credentials/usage_refresh.rs`) runs
    `ah browser run-script --service claude|gemini` for each account against
    its `browser_profile`, with the runtime in
    `crates/ah-cli/src/browser_usage_runtime.js`. The runtime is hosted by
    the Electron automation host by default (`execute_browser_script` in
    `crates/ah-cli/src/browser.rs`).
    - It runs only in the foreground. Without `--once` it loops.
    - It requires `credentials.usage-refresh.enabled` (default off, every 30
      minutes; `UsageRefreshConfig` in `crates/ah-credentials/src/config.rs`).
  - **Claude.** Claude is scraped from the DOM of `/settings/usage`, using
    selectors that were written against a fixture.
  - **Gemini.** Gemini was fetched from an endpoint shape that the provider
    does not serve: a cookie-authenticated `GET` of
    `/v1internal:retrieveUserQuota` on gemini.google.com. AL12b removed it
    (the runtime and the Electron adapter now refuse Gemini with no request,
    and `refresh-usage` skips Gemini accounts with that reason) and moved
    Gemini to the `google_code_assist.retrieve_user_quota` collector (§ Rank
    2: provider API collectors).
  - **Other agents.** Every other agent is skipped.
  - **API-key health probe.** `ah credentials verify` records the
    `anthropic-ratelimit-requests-*` headers of a Claude API-key health
    probe (`telemetry_from_claude_headers` in `health.rs`). It is the only
    place where headers from a successful response are recorded.
- **Header parsing exists, but only on faults.**
  `ah_credentials::limit_reset::classify_upstream_fault` parses these
  headers:
  - `anthropic-ratelimit-unified-<w>-status/-reset`, the aggregate unified
    pair and `-representative-claim`;
  - `x-codex-{primary,secondary}-used-percent` with `-reset-at` or
    `-reset-after-seconds`;
  - `anthropic-ratelimit-{requests,tokens,…}-*`;
  - `x-ratelimit-*`;
  - the 429 body fields and `Retry-After`.

  Its only caller is the proxy's error path (`crates/llm-api-proxy/src/proxy.rs`).
  When a 429 has no reset time, it falls back to `cached_rate_limits`, which
  reads `accounts.toml`.

- **Consumers.**
  - `score_account` (`crates/ah-credentials/src/selection.rs`) feeds the
    same `RateLimitInfo` to `weekly_pressure_score`, `new_window_bonus_score`
    and `five_hour_risk_score`.
  - The M11 planner reads `available_resets` and `reset_expiries`.
  - Two more local readers of `telemetry.rate_limits`:
    `plan_quota_from_rate_limits` for session cost
    (`crates/ah-cli/src/session_cost.rs`, about line 87) and
    `compute_remaining_quota` in `crates/ah-cli/src/agent/credential_selection.rs`
    (about line 413). `ah credentials verify --json` prints it
    (`crates/ah-cli/src/credentials/commands.rs`, about line 3324).
  - No reader on another device. Vault sync carries `RegistryAccountMeta`
    (`crates/ah-credentials/src/vault_payload.rs`), which has no telemetry,
    and it materializes accounts with `HealthTelemetry::default()`. So
    `rate_limits` never leaves the device that wrote it.
  - RAR wait-out and parking (`rate_limit_wait.rs` in `llm-api-proxy`,
    `rate_limit_parking.rs` in `ah-local-db`, `RateLimitWakeWorker` in
    `crates/ah-rest-server/src/rate_limit_wake.rs`) take the reset time from
    the fault.
- **Surfaces.**
  - `GET /api/v1/credentials` (`crates/ah-rest-server/src/credentials_provider.rs`,
    `CredentialHealthView`) carries no usage fields. Production builds it on
    an always-empty `InMemoryCredentialsProvider`
    (`DefaultServerDependencies::build` in `dependencies.rs`). AL7 replaced
    it with the registry-backed provider, closing
    `issues/2026-10-21-the-production-credentials-rest-api-serves-an-always-empty-in-memory-provider.org`.
  - The WebUI Credentials page (`webui/app/src/pages/credentials/`,
    `CredentialsManager.tsx`, `webui/shared/src/viewmodel/credentials-vm.ts`)
    shows urgency, expiry and last refresh. Its "reset" is the M11
    _use-a-reset_ action, not a window reset time.
  - `ah credentials verify --json` prints the merged usage observation.
  - No CLI command lists usage for all accounts.
  - The TUI shows only per-session context-token usage.
  - `webui/app/src/routes/portal/usage.tsx` is Agent Harbor's own billing
    usage, unrelated to provider limits.
- **Credential expiry.**
  - There is one `telemetry.expires_at`, set from OAuth validation or the
    credential's `expires_at` (`health.rs`).
  - Enrolled factors are vault sidecars
    `keys/{account}/two-factor/{label}.meta.json` (`FactorMetadata` in
    `two_factor.rs`).
  - Browser sessions carry a cookie `expiry_hint` (`BrowserSessionView`).
  - Per-executor urgency is `compute_refresh_urgency` in `refresh.rs`.

## Design

### Terminology

- **Account**: one entry of the credential registry, identified by
  `account_id = "<agent>:<name>"`. `<agent>` is the agent's canonical
  lowercase spelling (`AgentSoftware::cli_arg`, its `Display` form, as in
  `claude:work-a`; the registry's own serde spelling is `Claude`) and `<name>` is the registry name. This pair is already the
  registry's uniqueness key ([Credentials-Management.md § Account
  Metadata](Credentials-Management.md#account-metadata)), and it is
  preserved by vault sync across devices. ☐ Approved 2026-10-27 (Q81, Q86 of
  [Vault-Account-Credentials.md](Vault-Account-Credentials.md)): an account
  can have several credentials, one per device that uses it; observations
  through any of them are recorded under the account's `account_id`, and a
  device and the proxy also report their live sessions per account as a `load`
  observation, so selection counts the account's load on every device. ✓ The
  proxy's reports are implemented (2026-10-27) as window rows of kind `other`
  and scope `load/<reporter>`, which no surface renders as a window and no
  limit rule reads
  ([Vault-Account-Credentials-Operations.md § Implementation (phase 3)](Vault-Account-Credentials-Operations.md#implementation-phase-3));
  a workstation's own reports are not yet.
- **Limit provider**: whoever enforces the limit, derived from the agent and
  the credential shape. Examples: `anthropic` (Claude subscription),
  `anthropic-api`, `openai-chatgpt`, `openai-api`, `google-code-assist`,
  `github-copilot`, `cursor`, `xai`, `openrouter`, `deepseek`, `moonshot`,
  `zai`. The mapping is `limit_provider_for(agent, credential_shape)`.
  It reuses the shape detection that proxy-side auth switching already does
  (`credential_info_from_stored` in
  `crates/ah-credentials/src/provider_headers.rs`).
- **Window**: one limit the provider enforces, identified by
  `(account_id, window_kind, scope)`.
- **Observation**: one reading of one window, from one source, on one
  device, at one time.
- **Collector**: code that produces observations from one source for one
  limit provider.

### Data model

Serves: AL-AREQ1, AL-AREQ2, AL-AREQ5, AL-AREQ6.

All tables live in the daemon database (`crates/ah-local-db`). Each table
gets a SQLite migration and a matching Postgres migration, named
`YYYYMMDDNNNNNN_<name>.{up,down}.sql` under
`crates/ah-local-db/migrations/` and
`crates/ah-local-db/migrations/postgres/`. The server uses the same tables, which is why both
backends are needed. The migrations follow the house style of
`20261018000001_llm_proxy_tokens.up.sql`:

- `org_id TEXT NOT NULL` on every row;
- times as Unix-millisecond `INTEGER`;
- `CHECK` constraints on enumerations;
- a header comment that cites this spec.

Each migration takes a version after the migration head at the moment it
lands on `agents`. It is never renumbered afterwards, even when another
branch lands an earlier version first: a renumbered migration locks out
every database that applied the old version
([issue](../issues/2026-10-20-renumbered-wa5-migration-locks-out-databases-migrated-before-it-landed.org);
`docs/Database-Migrations.md` § Rules, rule 1).

The store is `AccountLimitStore<'a> { pool: &'a AnyPool }` in
`crates/ah-local-db/src/account_limits.rs`, written in the pattern of
`LlmProxyStore` (`llm_proxy.rs`) with `portable(...)` SQL.

The pure model (types, header and body parsers, the merge rule, staleness
and availability) and the collector trait live in a new crate,
`crates/ah-account-limits`, so the proxy, the CLI, the daemon and the server
share one implementation. It is a separate crate for two reasons:

- **No dependency cycle.** `ah-credentials` depends on `ah-local-db`
  (`crates/ah-credentials/Cargo.toml`), so the store in `ah-local-db` cannot
  use model types defined in `ah-credentials`. Both crates depend on
  `ah-account-limits` instead.
- **No route to the login drivers.** `ah-account-limits` must not depend on
  `ah-credentials`, which holds `login_driver.rs` and `RefreshOrchestrator`
  and re-exports them at its crate root. A collector in this crate therefore
  cannot start a login. See [Never logs in](#never-logs-in).

Code that needs the registry stays in `ah-credentials`: the credential-shape
detection (`credential_info_from_stored` in `provider_headers.rs`) computes
a `CredentialShape` value, and `ah_account_limits::limit_provider_for(agent,
shape)` maps it to a limit provider.

#### Window kinds and scopes

`window_kind` is one of these values:

| `window_kind` | Meaning                                | Examples                                                                                      |
| ------------- | -------------------------------------- | --------------------------------------------------------------------------------------------- |
| `rolling_5h`  | Session window of about five hours     | Claude `five_hour`; Codex primary at 300 minutes; Z.ai 5-hour                                 |
| `weekly`      | Seven-day window                       | Claude `seven_day`; Codex secondary at 10 080 minutes                                         |
| `daily`       | Calendar or rolling day                | OpenRouter `usage_daily`; free-tier daily caps                                                |
| `monthly`     | Calendar month or billing cycle        | Copilot premium requests; Cursor billing cycle                                                |
| `per_minute`  | Short API rate window                  | `x-ratelimit-*` request and token buckets                                                     |
| `credits`     | A balance rather than a window         | Codex credits; OpenRouter `limit_remaining`; DeepSeek and Kimi balances; Claude `extra_usage` |
| `overage`     | Paid usage beyond the plan             | `anthropic-ratelimit-unified-overage-*`                                                       |
| `other`       | A provider bucket with no known period | Gemini `buckets[]` until their period is confirmed                                            |

The kind is derived from the provider's own window length when the provider
gives one. For Codex that is `limit_window_seconds` or
`*-window-minutes`. 300 minutes maps to `rolling_5h`, 10 080 minutes to
`weekly`, and any other length to `other`, with `window_seconds` kept.

`scope` narrows a window. It is the empty string for the account-wide window,
and otherwise one of:

- a model family: `opus`, `sonnet` for Claude's `seven_day_opus` and
  `seven_day_sonnet`;
- a feature: `premium_interactions`, `chat` or `completions` for Copilot;
- a provider limit id other than `codex`: the Codex `x-<limit_id>-` headers, or
  `additional_rate_limits[].metered_feature` in the usage body (Codex reads
  it as the snapshot's `limit_id`), normalized to lower case with `_` for
  `-`, so that a header and a body observation of one limit merge. The
  limit's `limit_name` is the window's `label`;
- a bucket: `<modelId>/<tokenType>` for Gemini.

`label` is the provider's human-readable name of the window, where it has
one.

Two scopes of kind `other` are not provider windows. They are the 5-hour-limit marker rows of
AL48, `five_hour_limit/api` and `five_hour_limit/page`, whose `label` is the verdict `absent` or
`present`
([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)). No
surface renders them as windows.

#### Banked resets

Serves: AL-AREQ1, AL-AREQ6, AL-AREQ11, AL-AREQ17; milestones AL27 (AL-RESET-CREDITS) and CLD-M10.
This store reads and displays the resets; it never spends one (AL-AREQ8). A Claude reset is
claimed by the cloud launcher under CLD-AREQ17, through credentials
([Credentials-Management.md § Banked reset credits](Credentials-Management.md#mas-reset-credits)),
and a Codex reset by account selection.

Two providers let an account bank rate-limit resets, and both state them in the usage answer the
proxy already observes and the provider-API collectors already fetch:

| Provider           | Member of the usage body                                                                                                                                                                                                                                                                      | Source of the mapping                                                                                                                                                                                                                | Status |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------ |
| Codex (ChatGPT)    | `wham/usage` `rate_limit_reset_credits: {available_count: i64}` (optional), beside `rate_limit_upsell` (optional, opaque)                                                                                                                                                                     | `RateLimitStatusWithResetCredits` in `third-party/codex/codex-rs/backend-client/src/types.rs`, read by `get_rate_limits_with_reset_credits`                                                                                          | source |
| Claude (Claude.ai) | `/api/oauth/usage` `juniper_tide: {eligible, available?, next_available_at?, resets_per_week?, …}` and `cedar_ember: {eligible, at_limit?, grants[]?: [{id, type, resets_left, ends_at, clears, usable_now, use_requires_limit, paused?, …}], next_grant_id?, cooldown_until?, …}` (optional) | The Claude Code 2.1.300 and 2.1.322 bundles' own schemas for the body they fetch as `/api/oauth/usage?at_wall=1&skip_spend=1` and `?cedar_ember=1&skip_spend=1`; the grants' fields seen live on claude.ai's usage page (2026-12-10) | **U**  |

**U** means unconfirmed on the wire: no provider document states these members, the bundle shows
only how Claude Code reads them, and whether a plain `/api/oauth/usage` request (the provider-API
collector's) carries them is not known. On 2026-12-10 the grants' fields were seen live in the body
claude.ai's usage page reads (`/api/organizations/<org>/usage?cedar_ember=1&skip_spend=1`), with
`use_requires_limit: false` on every grant; the bearer request is confirmed by CLD-M10's live check
`live_usage_request_variants_compared` (plain, `cedar_ember=1` and `at_wall=1`, on a limited and an
unlimited account). Until then the served value says `confirmed: false`.

**Not a grant: `representative-claim`.** `anthropic-ratelimit-unified-representative-claim` names
the window the aggregate `-status` and `-reset` describe, which the header table already reads as
the binding window. The Claude Code bundle reads it the same way (the `rateLimitType` of a limit
error) and looks the reset offer up in the usage body for that window; its presence is not a
grant, and this spec does not read it as one.

**The row.** The count is a `credits` window with the scope `reset_credits`
(`ah_account_limits::RESET_CREDITS_SCOPE`), one per account:

- `limit_value`: the resets usable now. Codex: `available_count`. Claude: the next grant's
  `resets_left` when `usable_now` and not paused (`cedar_ember`, preferred when the account is
  eligible for it, since it states counts), else 1 when `juniper_tide.available`, else 0;
- `reset_at_ms`: when the next reset becomes available, when none is usable now and the body states
  it (`juniper_tide.next_available_at`, `cedar_ember.cooldown_until`); `NULL` for Codex;
- `label`: the windows a reset clears, from a fixed list of Claude window names only
  (`five_hour` for the session-limit reset, the next grant's `clears`); `NULL` for Codex;
- `unit` `resets`, `status` `ok`, no `used`, `used_percent` or `window_seconds`; `source`
  `proxy_body` or `provider_api` (or `browser_page` for the ChatGPT page, which reads the same
  JSON), `source_detail` the endpoint path.

**The banked-expiry row** (milestone CLD-M10, AL-AREQ17). Beside it, a Claude `cedar_ember`
body gives a second `credits` row, scope `reset_credits_expiry`
(`ah_account_limits::RESET_CREDITS_EXPIRY_SCOPE`):

- `limit_value`: every banked reset, usable now or not: `resets_left` summed over the grants;
- `reset_at_ms`: the soonest `ends_at` of a grant with resets left (when the soonest banked reset
  expires); `NULL` when none states one;
- `label`: the windows that grant clears; `unit` `resets`, `status` `ok`.

Each grant's own `ends_at`, `type`, `clears`, `usable_now` and `use_requires_limit` are kept in the
reading itself (`ah_account_limits::ClaudeResetGrant`), which `ah cloud resets read` prints; the store
keeps the soonest expiry, which is what the surfaces show and the depletion policy reads. The row is
read with the banked-reset row only when both have one `observed_at_ms` (the same body), so an old
expiry is never shown beside a newer count. `juniper_tide` states no grants and gives no expiry row.

An account that is not eligible (`eligible: false`), or whose body has neither member, gets no
row: the feature does not exist for it. 0 is a reading of its own and is stored. Nothing else of
the members is stored: no grant id (the claim reads it again at claim time), no label text, no
`event_props`, no upsell content. Codex's
`rate_limit_upsell` is noted by the parser (`ChatgptResetCredits::upsell_present`) and not
stored: Codex shows it only for the signed-in account, and its content is the backend's banner.

**Why a window and not a facts column.** `account_credential_facts` is per device and describes
the device's stored credential; a reset count is provider state of the account, the same on every
device, like a window. As a row of `account_limit_windows` it inherits, with no new code path: the
merge rule (the newest observation from any source or device), staleness and its as-of time
(`observed_at_ms`, which `MAS-INV26` asks for), history and its retention tiers (AL18), and
synchronization (AL15 to AL17 push and pull observations, whatever their kind and scope). **Why an
existing kind with a new scope, and not a new `window_kind`.** The `window_kind` `CHECK` of
migration `20261021000100_account_limits` would need a table rebuild on SQLite, and a device, a
server or a client of an earlier build would refuse or mis-render an unknown kind; a server that
predates AL27 stores, serves and synchronizes a `credits` row with an unknown scope unchanged. So
AL27 needs no migration. The cost is that every surface that renders `credits` rows must leave this
one out of its balances (the CLI, the WebUI and the dashboard summary do; Electron notifications
ignore `credits` rows already).

**Freshness.** The row has no limit to hold, so it is never **held**; it is **fresh** or **stale**
by the budget of any window, and, when it states a next availability that has passed since it
was read, **rolled over**: a reset is presumably available, not observed since. Surfaces show the
age (the as-of time) and these states; account selection applies its own thresholds to
`observed_at_ms` (`MAS-INV26`).

**Deduplication.** A changed count with every other value equal is a new value (the row's
`limit_value` is part of the rule, below), so it reaches the history and the synchronization at
once. Only this row's `limit_value` is: a credits balance can move with every response, and keeps
the ten-minute history period.

**Drift.** Each member is read after the body's variant and outside it (§ Variant recognition,
"Optional members"): a present member of a shape the parser does not know (not an object, a count
that is not a whole number from 0 to 1 000, a missing `eligible`) is a drift of **that member
only**. The row is left out, the stored count is not touched, every other window of the body is
recorded, and the drift is reported as a breakage event of the body's surface and recognised
variant naming the member's path (the proxy and the scheduler alike; the collector's outcome is
`ok`). No variant id is added.

**Passive only, with one reader that asks.** No collector, proxy path or scheduler sends a request
for the resets: the count rides the usage answer the agent or the collector already gets. The one
exceptions (Open Question 14, Option B) are the browser collector, whose claude.ai request is the
usage page's own `usage?cedar_ember=1&skip_spend=1`, and the cloud launcher, which reads each
account's usage body the same way through its web session and records the body's rows here ([Claude-Code-Web.md § Design: banked resets](3rd-Party-Agents/Claude-Code-Web.md#design-banked-resets-cld-m10-cld-m11)).
In particular:

- the provider-API collectors never send Codex's Luna Reserve opt-in
  (`x-openai-codex-luna-reserve: 1`; their request builder drops it even when a credential's
  headers carry it), never call Codex's list (`GET …/rate-limit-reset-credits`, CRED-SEL OD-33:
  only after probe P4) or claim (`POST …/rate-limit-reset-credits/consume`), and never call
  Claude's claim (`POST /api/organizations/{orgId}/reset_rate_limits`), which only the login's
  holder sends, under CLD-AREQ17;
- the proxy adds no header and no request; an agent's own opt-in header passes unchanged (the
  agent is then the client that applies the reserve);
- the agent-screen collector's collection-mode allow-lists hold no claim or list path. Its Codex
  TUI fallback route runs the Codex TUI, which asks with the opt-in set; collection mode strips
  every passive-read opt-in header (`ah_account_limits::screens::PASSIVE_READ_OPT_IN_HEADERS`)
  from what it forwards, so the provider never receives it from a collection, while an agent's
  ordinary session keeps its own header
  (`issues/2026-10-26-the-codex-status-screen-route-of-the-agent-screen-collector-opts-the-account-in-to-luna-reserve.org`,
  resolved).

**Not a selection input.** The selection snapshot keeps `available_resets` at 0
(`rate_limit_info_from_window`), and no availability, held-window or fault rule reads the row:
banked supply counts only when a claim is reachable without a human (`MAS-INV26`), which is
account selection's decision.

**Served form.** `AccountResetCredits` (REST, SSE, the CLI's `--json`) normalizes both providers:
`available_count`, `next_available_at_ms`, `window`, `observed_at_ms`, `freshness`, `source`,
`device_id`, `confirmed`, and, from the banked-expiry row, `banked_count`, `expires_at_ms` and
`expiring_window`. Surfaces word it by provider: Codex `3 banked`; Claude with grants
`2 banked · expires 18:00` (with `· 1 usable` when one is usable now, and `expired 18:00` once the
expiry has passed unobserved); Claude without grants `1 available`, `next: 18:00`, or
`0 available`.

#### `account_limit_windows`: latest state per window

One row per `(org_id, account_id, window_kind, scope)`. This is what the
dashboard reads.

| Column               | Type         | Notes                                                                                                                                                                                                       |
| -------------------- | ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `org_id`             | TEXT         |                                                                                                                                                                                                             |
| `account_id`         | TEXT         | `<agent>:<name>`                                                                                                                                                                                            |
| `agent`              | TEXT         | The agent's canonical spelling (`AgentSoftware::cli_arg`), as in `account_id`                                                                                                                               |
| `limit_provider`     | TEXT         | See Terminology                                                                                                                                                                                             |
| `window_kind`        | TEXT         | CHECK against the table above                                                                                                                                                                               |
| `scope`              | TEXT         | `''` for account-wide                                                                                                                                                                                       |
| `label`              | TEXT NULL    | Provider's name for the window                                                                                                                                                                              |
| `used_percent`       | REAL NULL    | 0-100, _used_. A provider that reports remaining is converted (`(1 - remainingFraction) * 100`)                                                                                                             |
| `used`               | REAL NULL    | In `unit`, when the provider gives counts                                                                                                                                                                   |
| `limit_value`        | REAL NULL    | In `unit`                                                                                                                                                                                                   |
| `unit`               | TEXT NULL    | `messages`, `requests`, `tokens`, `credits`, `usd`, `cny`, …                                                                                                                                                |
| `status`             | TEXT         | `ok`, `warning` (provider-signalled or ≥ 80 %), `limited` (provider says rejected, or ≥ 100 %), `unknown`                                                                                                   |
| `reset_at_ms`        | INTEGER NULL | Absolute reset time                                                                                                                                                                                         |
| `window_seconds`     | INTEGER NULL | Window length when known                                                                                                                                                                                    |
| `observed_at_ms`     | INTEGER      | Skew-corrected observation time (see [Multi-device synchronization](#multi-device-synchronization))                                                                                                         |
| `request_elapsed_ms` | INTEGER NULL | AL57: how long before `observed_at_ms` the reading's request was sent, ≥ 0; `NULL` when the source does not know. A duration, so skew correction leaves it unchanged. Read by the merge key's evidence time |
| `source`             | TEXT         | `proxy_header`, `proxy_body`, `provider_api`, `browser_page`, `agent_output`, `legacy_accounts_toml`                                                                                                        |
| `source_detail`      | TEXT NULL    | Header family, endpoint path, page or the probe tag `setup-token-probe`, with no query string and no identifiers                                                                                            |
| `device_id`          | TEXT         | Device that observed it (see [Multi-device synchronization](#multi-device-synchronization))                                                                                                                 |
| `observation_id`     | TEXT         | ULID of the observation that set this row                                                                                                                                                                   |
| `updated_at_ms`      | INTEGER      |                                                                                                                                                                                                             |

#### `account_limit_observations`: bounded history

The same columns as `account_limit_windows`, plus the fields below. Rows are
append-only.

- `observed_at_raw_ms`: the device clock reading;
- `reset_basis`: `absolute` or `relative`. `relative` means the source gave
  "resets in N seconds", and the device converted that to an absolute time
  with its own clock;
- `local_seq INTEGER`: strictly increasing per device. Used for
  synchronization;
- `received_at_ms`: when this database stored it;
- `future_skew INTEGER NOT NULL DEFAULT 0`: set when the corrected
  `observed_at` lies more than 60 s in the receiving database's future (see
  [Clock skew](#multi-device-synchronization)). A flagged row is kept in
  history and never becomes the latest row.

**Retention (AL18).** Besides the deduplication rule below, which writes at
most one row per window per 10 minutes while values are unchanged, history
keeps, per window (`org_id`, `account_id`, `window_kind`, `scope`):

- every observation less than 48 hours old (and every row in the future, a
  `future_skew` row);
- one observation per hour (the last in that hour) up to 30 days;
- one per day (the last in that day) up to 180 days;

and nothing older. Hours and days are UTC buckets of `observed_at_ms`;
"last" is by `observed_at_ms`, then `observation_id`, so the choice does not
depend on the order rows arrived in. This bound is enough for a usage graph
across a month and a weekly window's trend, and it keeps the table small:
with the busiest source (proxy headers on every response) deduplicated as
described below, it stays at tens of thousands of rows.

**What pruning never removes (AL18).** Whatever its age, a row is kept when
synchronization or the merge still needs it:

- the row a window's latest row was set from (`account_limit_windows.observation_id`):
  a re-merge after a skew change reads the window's history, and the pull
  serves that row's `local_seq` (see [Multi-device synchronization](#multi-device-synchronization));
- each device's highest `local_seq`: a device numbers its next observation
  one above it, and the server's `local_seq_conflict` answer names it, so
  pruning it would hand a number out again;
- this device's own rows that no server has acknowledged, while younger
  than 180 days: every own row while the configured `sync-server` has no
  cursor yet (whatever an enrolled executor's gateway has acknowledged),
  and otherwise those after the lowest `last_acked_local_seq` of its sync
  cursors (each `sync-server`, and an enrolled executor's gateway). The sync
  worker pushes exactly these. An older one is pruned like any other row: a
  server prunes it on arrival, so a cursor that never advances again (a
  removed enrollment, a `sync-server` that was replaced) holds 180 days of
  rows at most, not every row forever. An enrollment's own rows are not
  held before its gateway's first acknowledgement (no cursor names it
  yet); its gateway applies the same tiers to what it receives, so the rows
  pruned meanwhile are rows the gateway would prune too.

The 401/403 breakage rule (AL22) reads proxy evidence of the last hour, and
the deduplication rule the window's newest row; both lie in the full tier.
Exercise readings (AL23) are never written to history, so nothing of them is
pruned.

As implemented (AL18): `AccountLimitStore::prune_history` ranks each
organization's rows with window functions (only the rows before the end of
the UTC hour of the 48-hour cutoff, so the full tier is never sorted) in a
read, then deletes the selected rows in statements of 500 that re-check the
latest-row protection, so a pass never holds SQLite's write lock for long
against the proxy's writers; on both backends. It runs on a
timer of every open server that serves the store, a device daemon and
`ah server start` alike (`ah_rest_server::account_limits::retention`: five
minutes after start, then hourly), not on the refresh scheduler's tick: the
scheduler runs in device daemons only and its tick returns early while
refresh is off, while a server is where many devices' history accumulates.
A pruned observation id is no longer known to the store, so a device that
re-sends it (a restored older database) has it stored again and pruned
again on the next pass; the merge key keeps the latest row correct.
A server whose database login may not reach the account-limit tables (a
hosted server, where they are unserved) logs that once and stops the timer
instead of failing every hour.

**Deduplication.** An observation whose values equal the latest row for its
window (the same `used_percent`, `used`, `status` and `reset_at_ms` ±
60 s, and for the banked-reset row the same `limit_value`) updates `observed_at_ms` of the latest row but is **not** appended to
history, unless the latest stored history row for that window is older than
10 minutes. Without this rule, the proxy would write one history row per LLM
response. A reading whose probe-ness differs from the latest row's (the setup-token probe's
`source_detail` tag, [Counting probe calls](#counting-probe-calls), against the proxy's) is never a
duplicate, so every probe call reaches history.
response.
The banked-reset count joined the rule with AL27: it changes only in `limit_value`, and rarely,
and without it a changed count read within ten minutes of the last history row would reach neither
the history nor, since the sync worker pushes history rows, any other device. Every other
`limit_value` stays out of the rule. A credits balance can change with every response (Codex's
`x-codex-credits-balance` header rides each one), so comparing it would write the one history row
per response that the rule prevents; its latest row is still current at once.

#### `account_credential_facts`: expiry and health, latest per account

One row per `(org_id, account_id, device_id)`. Expiry can differ per device,
because lineages are per executor
([Credential-Automation.md § Per-Executor Lineage](Credential-Automation.md#per-executor-lineage-and-the-profile-model)).
No column holds secret material.

| Column                                                    | Notes                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `signed_in`                                               | `signed_in`, `signed_out`, `invalid` (401/403 or revoked), `unknown`                                                                                                                                                                                                                                                                                                             |
| `credential_kind`                                         | `CredentialKind` (`StaticKey`, `LongLivedIssuedToken`, `RotatingToken`, `BrowserSession`)                                                                                                                                                                                                                                                                                        |
| `access_expires_at_ms`                                    | OAuth access-token expiry from the stored credential (`claudeAiOauth.expiresAt`, Gemini `expiry_date`, the JWT `exp` of Codex tokens)                                                                                                                                                                                                                                            |
| `refresh_expires_at_ms`                                   | Refresh-token expiry when the provider states one; otherwise NULL, which is shown as "not stated"                                                                                                                                                                                                                                                                                |
| `issued_token_expires_at_ms`                              | Long-lived issued token (`claude setup-token`) expiry                                                                                                                                                                                                                                                                                                                            |
| `session_expires_at_ms`                                   | Earliest relevant cookie expiry of the browser session (`BrowserSessionView.expiry_hint`)                                                                                                                                                                                                                                                                                        |
| `plan_tier`                                               | Provider plan (`max`, `pro`, `plus`, `team`, Copilot `copilot_plan`, Gemini `currentTier.id`). From AL48 a Claude `max` with a `rateLimitTier` of `default_claude_max_20x` or `default_claude_max_5x` is stored as `max_20x` or `max_5x`, and is served as the plan tier Ultra or Max ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)) |
| `last_verified_at_ms`, `last_verify_result`               | From `HealthTelemetry`                                                                                                                                                                                                                                                                                                                                                           |
| `refresh_urgency`                                         | From `compute_refresh_urgency`                                                                                                                                                                                                                                                                                                                                                   |
| `factors_json`                                            | JSON array of `{kind, label, enrolled_at}`, copied from `FactorMetadata` (`two_factor.rs`). Never a seed, code or secret. There is no factor health: `FactorMetadata` records none, and nothing records a factor's last use today                                                                                                                                                |
| `observed_at_ms`, `source`, `device_id`, `observation_id` | As for windows; `source` may also be `credential_metadata`, facts derived on the device from local metadata (below), ranked between `agent_output` and `legacy_accounts_toml`                                                                                                                                                                                                    |

**Deriving the facts from local metadata (AL6).** The daemon's server, which
holds the registry, derives one row per registry account for its own device
(`ah_credentials::account_limits::facts`), with no network call, and stores
it with `source = credential_metadata`:

- The expiries come from the stored credential when it is stored in the
  clear. A credential encrypted at rest is not decrypted; the registry's
  `telemetry.expires_at` stands in for its expiry, in the column its
  `credential_kind` implies (the access column for a long-lived issued
  token of a provider with reusable refresh tokens, Gemini CLI and agy,
  which is an OAuth login whose stated expiry is the access token's). A
  JWT is decoded without verification only to read `exp` (and the ChatGPT
  plan of a Codex id token); nothing of it is stored. A plan name read from
  the stored credential is stored only when it is a short lowercase
  identifier; agy's `token.expiry` is its access expiry.
- `signed_in`, first match wins: no stored credential is `signed_out`; a
  re-login expiry in the past is `signed_out` (the refresh token's when
  stated, else the issued token's, else the browser session's, else the
  access token's when the credential has no refresh token); the last
  verification (`success` is `signed_in`, `invalid` is `invalid`,
  `expired` is `signed_out`); an account whose registry status is
  `expired` is `signed_out`; else `unknown`.
- **Later evidence overrides a verdict (AL-INVALID-FIX).** A _verdict_ is
  an `invalid` or `signed_out` state that rests on an answer at a known
  time: a failed `invalid` or `expired` verification
  (`last_verified_at_ms`), or a refresh collector's `invalid` or
  `signed_out` outcome (AL10, the collector's `last_attempt_at_ms`). When a
  window of the account, observed on the same device as the facts row, was
  observed from a provider response that accepted the credential (`source`
  `proxy_header`, `proxy_body` or `provider_api`) strictly after the latest
  verdict, the credential has served the provider since, and the served
  `signed_in` is `signed_in`
  (`ah_account_limits::signed_in_given_evidence`). Only the same device
  counts: a verdict is about that device's stored copy, and another
  device's success says nothing about it (a rotated refresh token works on
  one device only). Such rows prove acceptance because the proxy records
  no window from a response that refused the credential (401 or 403),
  parses a usage body only from a 2xx, and a collector records windows
  only on success. A 429 does count: Anthropic and OpenAI authenticate a
  request before they rate-limit it (an unknown or revoked credential is
  answered 401 `authentication_error`), and the per-account headers a 429
  carries (`anthropic-ratelimit-unified-*`, `x-codex-*`) name the account's
  own windows, which the provider can report only for a credential it
  identified; a 429 without such headers (an edge or per-IP limit) records
  no window and is no evidence. The override never applies to a state
  with no verdict time (no stored credential, a lapsed expiry) or to a
  credential whose stated refresh, issued-token or session expiry has
  passed. It is the served state only: it is applied when the REST server
  reads the rows, so the list, the SSE events (a change of the served
  state sends `credentials_updated`), the credential summary and the CLI's
  offline reading agree, but the stored row and `accounts.toml` are not
  rewritten, and selection, which reads the registry status, still
  excludes an account a failed verify left `error` until a successful
  `ah credentials verify` makes it `active` again. Whether the proxy's
  evidence should also clear such a stale registry status is Open
  Question 13.
- **Verifying a Claude setup token (AL-INVALID-FIX).** A setup token
  (`CLAUDE_CODE_OAUTH_TOKEN`) is granted only `user:inference`, so
  `ah credentials verify` never sends it: it can make no metadata call, and
  an inference call would spend quota (AL-AREQ11). Verify checks it
  structurally and by the `expires_at` the stored payload states: a past
  expiry is `expired`, otherwise `success` with `api_verified` null (no
  provider request). Before this rule the payload fell through to "missing
  required credential fields" and verify recorded `invalid` and registry
  status `error` for a token that served inference.
- `refresh_urgency` is `compute_refresh_urgency` over that re-login expiry,
  with a 30-minute lead and a failed `invalid` verification as the reactive
  trigger; NULL when the kind is unknown.
- `HealthTelemetry.consecutive_failures` and `next_verify_after` have no
  column and are not copied.
- It recomputes at start, whenever the size or modification time of
  `accounts.toml` or of any file under `keys/` changes (checked once a
  second, at most 20,000 files and no symbolic link followed; vault sync
  materialization, `ah credentials verify`, a refresh and an enrollment all
  write there), and every 5 minutes, because the signed-in
  state and the urgency depend on the time. A row is stored only when a
  column other than the observation time and id changed, so an unchanged
  recomputation sends no `credentials_updated`.

#### `account_limit_collector_state`: scheduler bookkeeping

One row per `(org_id, account_id, collector)`, local to each device and
never synchronized. Columns:

- `next_due_at_ms`
- `last_attempt_at_ms`
- `last_success_at_ms`
- `consecutive_failures`
- `backoff_until_ms`
- `last_outcome` (`ok`, `signed_out`, `invalid`, `throttled`, `drift`,
  `unsupported`, `error`)
- `last_error_code` (a typed code, never a provider response body)
- `last_variant` (AL24, see [Collector health](#collector-health)): the
  variant id the last parsed answer matched, or `unknown`; `NULL` until a
  run parsed an answer. Set by a success and by a drift; an answer that ends
  in `signed_out` or `unsupported` (an agent's sign-in or no-usage screen)
  carries no variant and leaves it as it was
- the fallback exercise's columns (AL23, migration
  `20261025000200_account_limit_fallback_exercise`, see
  [Collector health](#collector-health)): `last_exercise_outcome`
  (`agree`, `disagree`; `NULL` until an exercise read an answer),
  `last_exercise_at_ms` (every exercise run, whatever its outcome),
  `exercise_disagreements` (consecutive disagreements; an agreement resets
  it) and `last_exercise_primary` (the collector the last exercise compared
  with); set only on a fallback an exercise ran
- `refused_requests`, the agent-screen collector's count of requests
  collection mode refused, by host and path template (AL19)

#### `account_limit_sync_cursors` and `account_limit_sync_devices`: synchronization progress

The two sides of synchronization keep different state, so they get two
tables with their own keys:

- `account_limit_sync_cursors`, on a device: one row per `server_id`,
  holding `last_acked_local_seq`, `last_pulled_cursor`, `clock_skew_ms` (the
  value of the server's last acknowledgement; see
  [Clock skew](#multi-device-synchronization)) and `last_contact_at_ms`.
- `account_limit_sync_devices`, on the server: one row per
  `(org_id, device_id)`, holding `last_ingested_local_seq`, `clock_skew_ms`
  (the smoothed estimate) and `last_seen_at_ms`. From AL16 it also holds
  `client_name`, the named API key the device id is bound to (migration
  `20261025000300`; see Multi-device synchronization).

Both tables are created by AL1's migration and filled from AL15 on.

#### Staleness and presumed resets

Each window row is classified when it is read, and the classification is
never stored:

- **held**: `status = limited` and `reset_at > now`. A limit the provider
  reported holds until the reset time the provider gave, however old the
  observation is. The row stays authoritative and is never shown as stale
  or unknown. A newer observation (from any source or device) can still
  replace it under the merge rule, for example after the operator spends a
  reset (M11).
- **rolled over**: `reset_at <= now` and `observed_at < reset_at`. The
  provider has reset the window since it was last read. The wire serves
  `used_percent` as _presumed_ 0 and `status` as `unknown` until a new
  observation arrives, and surfaces show the window's reset time only
  (AL51, below). This is what lets the dashboard answer "available now?"
  correctly for an account nobody has used since its reset. A refresh that reads the window
  again ends the presumption: from AL44 a reading that says no instance is
  open (nothing used, no reset time: the Claude usage API's answer between
  windows) replaces the rolled-over row under the merge rule's _idle_
  instance ([Merge rule](#multi-device-synchronization)), so the row is
  fresh at 0 % rather than presumed. Whether the dashboard should show the
  presumed 0 at all was Open Question 23.

  **Decided (operator, 2026-11-04), Option B of Open Question 23.** The
  presumed 0 stays only where it decides something: the availability rule
  ([Availability](#availability)), the 5h underutilization score and the
  AL28 and AL45 orders. It is no longer shown.

  ✓ **Implemented (AL51): a rolled-over window shows its reset time only.**
  On the WebUI, the TUI (and `ah account-limits`, which shares
  `dense::bar_of`) and `ah credentials status`, the window's cell reads
  "reset at 14:05" (the friendly clock time of
  [WebUI dashboard](#webui-dashboard), "Times") and nothing else: no share,
  no bar or dashed empty bar, no ideal-burn marker, no ETA, and no
  "0% (presumed)". Its accessible name and hover read "5h limit reset at
  14:05; not read since". The row detail keeps "reset 14:05 — not observed
  since" without a share. The wire does not change: REST and `--json` still
  serve the window with `used_percent` 0 and `status` `unknown`, so every
  client orders and answers "available now?" alike.

  _As implemented (AL51)._ The rule is classified at each surface's own
  clock, so a window that rolls over while a page, a TUI or a watched table
  is open turns into the reset-only cell with no new reading.
  `ah_account_limits_hub::dense::bar_of` returns `BarCell::RolledOver` (with
  the reset time) for such a window (the `Bar::rolled_over` flag is gone), and
  `dense::rolled_over_cell` and `dense::rolled_over_detail` hold the two
  phrasings the terminal surfaces print; the WebUI view model's
  `rolledOverCellLabel` and `rolledOverDescription` hold the same words, and
  each surface's tests assert them literally. A server that says
  `rolled_over` without a reset time reads `reset since`, the Data column's
  freshness word. In the view model a rolled-over `LimitBarModel` has `kind`
  `reset` (`percent`, `percentLabel`, `expectedPercent` and `eta` `null`,
  `resetLabel` the cell's text), and the detail's `WindowMeterModel` has
  `display` `reset` (no share, no counts, no status badge, no meter); the
  Credentials page's limits summary prints the same `reset at 14:05`. The
  terminal detail lines drop the previous reading's counts too, since they
  are a share in other units. `ah credentials status` classifies with
  `dense::rolled_over` rather than the served word alone, so its 5H, WEEKLY
  and OTHER cells (and the OTHER column's peak) roll over at the command's
  clock as the other surfaces do, and its rolled-over clock time is the
  friendly one (`friendly_local_clock`), not the table's `Oct 21 14:05`.
  `windowUsedPercentAt`, `windowStatusAt`, `pacing_at`, `depletion_key_at`
  and the orders are unchanged and still read the presumed 0.

- **fresh**: neither of the above, and
  `now - observed_at <= freshness_budget(row)`.
- **stale**: neither of the above, and older than that budget. The values
  are still shown, with the age and a stale badge.

`freshness_budget(row)` is the longer of two values: 15 minutes, and twice
the interval at which the account is _expected_ to be observed again. The
expected interval is the account's current computed interval when the
scheduler covers it (rules 1-6 of [Refresh scheduler](#refresh-scheduler),
stored as `next_due_at_ms - last_attempt_at_ms`); an idle account at the
2-hour rule therefore stays fresh for 4 hours, and does not read stale for
most of its idle time. For an account the scheduler does not cover
(`refresh-enabled` off, no collector, or before AL10 has landed) the budget
is 15 minutes for every source, so that "stale" means "nobody has looked
at this account recently". The source of an observation does not change
its budget.

#### Availability

`availability(account)` is computed when a surface reads it, as
`{state, available_at_ms, reason, stale}`:

- `state = unknown` when `signed_in` is `signed_out` or `invalid`
  (`reason` names it), or when the account has no window at all
  (`reason = no_source`).
- `state = at` with `available_at_ms` when any window is **held**: the
  latest `reset_at` among the held windows (the same rule as the wait-out:
  [Credentials-Management.md § Extracting the Limit Reset Timestamp](Credentials-Management.md#extracting-the-limit-reset-timestamp-across-session-and-weekly-windows)).
  `stale = false`, because a held limit does not age.
- `state = unknown` with `reason = limited_reset_unknown` when a window's
  latest row is `limited` with no `reset_at` (for example a 429 without
  reset headers): the account is limited until a time nobody reported.
  `stale` is that window's staleness.
- `state = now` otherwise. `stale = true` when no window of the account is
  `fresh`, that is every window is `stale` or `rolled_over` (the account
  was not limited when last seen, but nobody has looked since), with
  `reason = stale`. **A rolled-over window is no evidence of freshness
  (AL57).** Its presumed 0 % says that the provider reset the window, not
  that anyone has read the account since: an account whose only standing
  reading is a weekly share four days old, beside a 5-hour window whose
  reset has passed, was last looked at four days ago. Before AL57 the rule
  was "every window is `stale`", under which such an account read as
  available now and not stale.
- **An `overage` window is never a limit to wait for (AL-INVALID-FIX).**
  Extra usage is an alternative to the plan windows: a `rejected`
  `-overage-status` says only that extra usage does not cover a request, and a
  successful response to an account without extra usage carries it with no
  reset (observed live, 2026-10-24). So an `overage` row is left out of the
  held and `limited_reset_unknown` rules above and of
  `latest_held_window` (the proxy's reset fallback and the selection
  snapshot read it), though it still counts for staleness. The fault
  classifier counts an `overage` as exhausted only when no plan window is.
  A `limited` overage is shown as "extra usage: not available" (CLI) and an
  "Extra usage" meter reading "not available" with no bar (WebUI), never as
  a limit. Whether an `allowed` overage beside a spent plan window makes
  the account available now is open
  (`issues/2026-10-21-a-rejected-unified-overage-window-is-read-as-an-exhausted-limit.org`).

"Sort by soonest availability" orders accounts in four groups:

1. accounts available now and not stale, by the highest `used_percent`
   among their windows, lowest first;
2. accounts available now but stale, in the same order;
3. accounts with a known `available_at`, earliest first;
4. accounts whose availability is `unknown`, last.

**Who reads `stale` (AL57).** The rule above is computed once, by
`ah_account_limits::availability`, and served as `availability.stale` and
`reason`. Its readers, each of which moves an account that has no fresh
window but a rolled-over one from "available now" to "available now
(stale)": the sort's group 1 in the server's `sort=availability`
(`availability_order`), in the hub's dense listing (`dense::availability_order`)
and in the WebUI (`compareByAvailability`); the WebUI's `stale` state filter;
the TUI's "available now (stale reading)"; the CLI's and REST's
`reason = stale`. A surface that re-reads availability at a later clock
than the server's (the WebUI's `availabilityAt` and the hub's
`dense::availability_at`, when a served hold has passed) treats the held
windows as rolled over and keeps the served freshness of the others: the
account is `now`, stale unless another served window is `fresh`. Before
AL57 they answered `stale = false` there. `limited_reset_unknown` keeps
its own window's staleness, and the scheduler's refresh decisions read
each window's freshness, not `availability.stale`, so neither changes.

#### Pacing and the underutilization score

Milestone AL28 (AL-WEBUI-SORT, operator request 2026-10-26). The dashboard's default order lists
the accounts whose rolling 5-hour limit is used most slowly, compared with linear pacing, first:
those are the ones with the most headroom left to spend before their window resets. This section
is the one definition of that **5-hour underutilization score**. It is computed by
`ah_account_limits::pacing` (`crates/ah-account-limits/src/pacing.rs`), served with each account
on REST (`pacing`, [REST API](#rest-api)), and evaluated by the same arithmetic in the WebUI view
model (`pacingOf` in `account-limits-vm.ts`). A shared set of vectors,
`crates/ah-account-limits/tests/fixtures/pacing/vectors.json`, is checked by the tests of both, so
the two cannot drift apart.

Inputs are the account's windows as served at the reader's clock `now`, after the presumed reset
of [Staleness and presumed resets](#staleness-and-presumed-resets): a rolled-over window reads a
presumed 0 % with status `unknown`. Only the **account-wide** windows count (scope `""`): the
`rolling_5h` window `F` and the `weekly` window `W`. A scoped (per-model) window is not the
account's limit.

```text
u     = F.used_percent / 100                 (a negative reading counts as 0)
L     = F.window_seconds × 1000              (else 5 h when not stated, or stated as 0 or less)
start = F.reset_at - L
e     = min( max(now - start, 60 000 ms) / L , 1 )
score = u / e                                (0 when u = 0)
```

- **Depleted override.** A window is depleted when its status is `limited` or its
  `used_percent` is at least 100. When `F` or `W` is depleted, the account's `state` is
  `depleted`, with no score: it is the +infinity of the order and is listed last.
  `depleted_window` names `rolling_5h` when both are.
- **The floor.** `e` divides by the elapsed time floored at one minute. Without the floor, a
  request in the first seconds of a window would score near +infinity, so a freshly opened window
  would rank as the most over-used account of all. With it, 1 % used in the first minute scores
  3.0, a finite "faster than pace".
- **Nothing used.** `u = 0` scores 0, the most underutilized an account can be, whether or not a
  reset time is known.
- **A reset already passed.** A reading observed after its own reset time, not presumed rolled
  over, counts the whole window as elapsed (`e = 1`): the score is then `u` itself.
- **Unknown.** No `F`, an `F` without `used_percent`, or an `F` with a used share but no
  `reset_at` gives `state: unknown`, with no score. Unknown accounts are ordered after every
  finite score and before the depleted accounts. They have no reading to rank. Leaving them last
  would put an account that may be idle below one that cannot be used at all.
- **Served form.** `pacing = {state: paced | unknown | depleted, score, used_fraction (u),
expected_fraction (e, as the score divides by it, so score = u / e exactly), depleted_window,
nearest_reset_at_ms}`. JSON has no infinity, so a depleted account's score is `null` and its
  `state` says why.

**Order.** `paced` by score ascending, then `unknown`, then `depleted`. The depleted accounts are
ordered by their **depleted group** (milestone AL45, operator request 2026-11-02, as the manager
read it; confirmed by the operator on 2026-11-04, [Open Question 24](#open-questions)):

1. **weekly-depleted** accounts first: the account-wide `weekly` window is depleted (`limited`, or at
   least 100 % used), whatever the 5-hour window reads. They are ordered by the weekly window's
   `reset_at`, soonest first, the ones whose provider states no weekly reset last;
2. then **5h-depleted** accounts: the account-wide `rolling_5h` window is depleted and the weekly
   is not. They are ordered by the 5-hour window's `reset_at`, soonest first, no stated reset last.

The group is not `depleted_window`, which names `rolling_5h` when both windows are: an account
whose weekly window is depleted cannot be used until the weekly reset, whatever its 5-hour window
does, so that reset is the one it waits for. Every remaining tie, in every class, is broken by
`account_id` in byte order (`pacing_order`, then `depleted_order`, then the id). The order is total
and deterministic on every surface. The windows are read as served at `now`, so a weekly window
that rolls over leaves the group at its reset, without a new reading.

**The ideal-burn marker.** The dense table draws, on the 5-hour and the weekly bar, a line at
`expected_pct = elapsed / L × 100` (`expected_fraction` without the one-minute floor, clamped to
0-100; a `weekly` window with no stated length is 7 days long). A fill at or left of the line is
_under_ ideal burn, right of it _over_. A rolled-over window has no marker, because the next
window's start is not known.

**The other orders** the WebUI offers. The set is open: a new key needs a comparator and a label.

- **Time to nearest reset**: `nearest_reset_at_ms`, the earliest `reset_at` after `now` among the
  account's windows, soonest first. The banked-reset row is left out, since its time is when a
  reset becomes claimable ([Banked resets](#banked-resets)), not when a limit resets. An account
  with none ahead goes last.
- **Alphabetical**: by `account_id`.
- **Account age**: by the registry account's creation time (`created_at_ms`, from `accounts.toml`
  `created`), oldest first. An account the server knows only from stored observations has no age
  and goes last.
- **Soonest available** (AL5, [Availability](#availability)), as before.
- **By provider** (AL5; the order within a provider is AL45's, operator request 2026-11-02, as the
  manager read it, confirmed 2026-11-04, [Open Question 24](#open-questions)): the accounts are grouped by limit
  provider, and within a provider they are listed in three tiers:
  1. the weekly-depleted accounts, by the weekly reset, soonest first, no stated reset last;
  2. the 5h-depleted accounts, by the 5-hour reset, soonest first, no stated reset last (the two
     depleted groups and their order are the default order's, above);
  3. every other account, by the **weekly remaining share** (`100 - used_percent` of the
     account-wide weekly window as shown at `now`, a rolled-over window's presumed 0 % included,
     a negative reading counting as 0 used), most remaining first. An account with no weekly
     share (no weekly window, or one without `used_percent`) goes last.

  The groups are ordered by the limit provider's id on the terminal surfaces and on REST
  (`sort=provider`), and by its label on the WebUI, which heads each group with the label. Before
  AL45 a provider's accounts were ordered by account id.

Ties fall to `account_id` in every order. The chosen order is a per-browser preference, kept in
`localStorage` under `agent-harbor.account-limits.sort` like the WebUI's theme. A value the page
does not know reads as the default.

**As implemented (AL45).** The rules are `ah_account_limits::depletion_key` (the group, its
reset, the weekly remaining share, from the windows as served), `depleted_order` (applied after
`pacing_order` in the default order) and `provider_member_order` (applied after the provider in
the by-provider order), in `crates/ah-account-limits/src/pacing.rs`. Every Rust surface sorts
through `ah_account_limits_hub::dense::sort_accounts`: `ah account-limits`, `ah credentials
status`, the `ah tui` limits page, and the REST list's `sort=provider` (which `ah credentials
status` asks for by default). The CLI evaluates `provider` again at its own clock, as it evaluates
the other orders except `availability`, so a watched table re-orders as windows change and a hub
that predates AL45 lists the same as a current one. The WebUI view model evaluates the same rules
at render time (`depletionKeyOf`, `compareDepleted`, `compareProviderMembers` in
`account-limits-vm.ts`). Shared vectors,
`crates/ah-account-limits/tests/fixtures/pacing/order_vectors.json`, give each case's expected
default and by-provider orders and are checked by the tests of both. The served `pacing` is
unchanged: the depleted group is evaluated where the order is, never stored. The request
described a base ordering ("provider, weekly-depleted, 5h-depleted, weekly-remaining desc") that
no spec, milestone or surface had written down; how it is applied here is the manager's reading,
which the operator confirmed on 2026-11-04 ([Open Question 24](#open-questions)): the default order stays
the 5h underutilization score, whose depleted tail takes the two depleted groups so that every
surface's default view shows the new level, and "by provider" takes the stated tiers within a
provider. The 5h-depleted tier's order by the 5-hour reset is the manager's reading too; the
request named the weekly-depleted level only.

**The ETA to a limit (AL44, operator request 2026-10-30).** From the same inputs as the score, the
dashboard says when a window runs out at the current burn rate. It is defined per window, for the
account-wide `rolling_5h` and `weekly` windows (`ah_account_limits::limit_eta` and `limit_etas`,
beside `pacing` in `crates/ah-account-limits/src/pacing.rs`). With `u`, `L` and `start` as above
for that window (a `weekly` window with no stated length is 7 days long):

```text
elapsed   = max(now - start, 60 000 ms)      (the score's one-minute floor)
exhausted = start + elapsed / u              (the burn since the window opened, extended to 100 %)
```

- **`exhausts_at`** with `at_ms = exhausted` when `exhausted < reset_at`: the window runs out
  before it resets. Since `u < 1` below depletion and `elapsed >= now - start`, `exhausted` is
  never before `now`. The projection is rounded to the millisecond, so one that lands on the reset
  within floating-point error is the reset.
- **`not_before_reset`** when `exhausted >= reset_at`: the window resets first. A reading observed
  after its own reset (not presumed rolled over) is here too.
- **`limited`** with `at_ms = reset_at` (or none, when the provider gave no reset) for a depleted
  window (`limited`, or at least 100 % used).
- **`idle`** when `u = 0`, a rolled-over window's presumed 0 included: there is no burn to project.
- **`unknown`** for a window with no `used_percent`, or a share without a `reset_at` or a known
  length: its start, and so its rate, is not known.

REST serves it as `limit_eta: {rolling_5h?: {state, at_ms}, weekly?: {state, at_ms}}` beside
`pacing` ([REST API](#rest-api)). The WebUI view model evaluates the same arithmetic at render time
(`limitEtaOf`), as it does the score, and the shared vectors
`crates/ah-account-limits/tests/fixtures/pacing/eta_vectors.json` are checked by the tests of both.
The dense table shows it under each bar ([WebUI dashboard](#webui-dashboard)).

**Cross-reference: account selection.** Credential selection uses the same pacing metric:
[Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy),
the 5-hour admission stage of `MAS-INV1` / `MAS-INV2` and the reserve planner's 5-hour inputs.
CRED-SEL / MAS should read `ah_account_limits::pacing` rather than define a second one. This
milestone changes no selection behavior ([AL-AREQ8](#al-areq8-non-goal-changing-the-selection-policy-or-spending-resets)):
the score orders the dashboard only.

**Runway (AL-AREQ13)**. The ETA above extends the burn since the window
opened; the runway uses the burn of the last 30 minutes, so it follows a change of pace at once.
Per account and window, from `account_limit_observations` merged across every device (the hub's
fleet view, [Hub as the source of truth](#hub-as-the-source-of-truth)):

```text
rate     = EWMA of delta(used_percent) / delta(t) over the observations of the last 30 minutes
           (half-life 10 minutes; a window that reset restarts it)
point    = 100 %   (the proxy switches accounts on the limit's 429,
                    Remote-LLM-Proxy-Account-Selection.md § Runtime switching and wait-out)
runway   = (point - u) / rate
```

**The estimator `[status:proposed]`.** The EWMA is the decayed time-weighted slope: each pair `a`, `b` of consecutive observations (oldest
first, `dt = b.t - a.t > 0`) weighs `w = 0.5 ^ ((now - b.t) / 10 min)`, and `rate = Σ w·Δu / Σ w·dt`
(one constant slope is that slope whatever the weights are). A window reset restarts the series:
the last pair whose used share dropped, or whose later observation was made at or after the earlier
one's reset time, cuts everything before it. An observation in the future of the server's clock is
left out. `u` is the used share of the window as served (a presumed 0 once rolled over), and a
window that is limited or at least 100 % used is `limited`, whatever its rate.

Its states mirror the ETA's: `exhausts_at` (`now + runway` before the reset), `not_before_reset`,
`limited`, `idle` (no movement in 30 minutes) and `unknown` (fewer than two observations in 30
minutes). The binding window is the one with the earliest `exhausts_at`. REST serves it as
`runway: {rolling_5h?, weekly?: {state, at_ms, rate_pct_per_hour}, binding}` beside `limit_eta`;
the CLI's account view and the TUI limits page show it next to the ETA. The ETA stays the
dashboard's measure of pace over the whole window; the runway is the near-term figure the session
viewer shows.

**Plan worth (AL-AREQ12)**. Each account carries `plan_price_usd_month`, set
in its account configuration; when unset it defaults to the price of the matching row of
`crates/ah-llm-cost/data/plan-capacity-priors.toml`, and an account with neither has no plan cost.
A plan's worth per month for a model class and mode is its weekly $K$ × 4.35 (or, for a plan
with no weekly window, its longest window's $K$ × the windows in a month), with $K$, its basis and
interval as [Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)
defines. The listing has one row per account, model class and speed mode the oracle prices: each
series with a prior (the plan's rows, the classes and modes `[weights]` derives from them) and
each series of the account's served traffic with usable window observations, whether or not it has
a prior. It shows, per row: plan, model class, mode, price, monthly worth, worth per dollar,
basis, interval, observation count, `assumed_tier` and `unrescaled`. A prior is rescaled to the
account's cache mix with the window meter's weights per token kind, fitted offline from the fleet's
Prometheus series under every hypothesis of how the provider meters its accounts, and recorded in the
priors file, by a reviewed change, only under the hypothesis the evidence supports; a `prior` row
whose prior is not rescaled is
`unrescaled`. It is served as `GET
/api/v1/account-limits/plan-worth` and printed by `ah account-limits plan-worth [--json]`
([CLI/account-limits.md](CLI/account-limits.md#ah-account-limits-plan-worth)). The server
computes it from its own store and keeps each organization's listing for five minutes; the session
viewer and the usage summary price subscription requests with it. Plan worth is published outside
the self-hosted WebUI; the self-hosted WebUI shows no plans view.

#### Accounts with no 5-hour limit (AL48, operator 2026-11-03)

Milestone AL48. Serves: AL-AREQ1, AL-AREQ9. **Source:** the Anthropic @claudeai announcement of
2026-10-30 and secondary reports, relayed by the operator on 2026-11-03. Every fact in this
subsection comes from that announcement. None has been verified live yet (**NEEDS-LIVE**, AL48's
manual steps).

**What changed.** Anthropic renamed its two Max plans and removed the 5-hour limit from one of
them, for verified accounts only. The weekly caps are unchanged on every plan.

| Plan tier (`plan.tier`) | Label       | Price | Formerly | 5-hour limit                                                                                                               |
| ----------------------- | ----------- | ----- | -------- | -------------------------------------------------------------------------------------------------------------------------- |
| `pro`                   | Pro         |       |          | Yes                                                                                                                        |
| `max`                   | Max         | $100  | Max 5x   | Yes, kept                                                                                                                  |
| `ultra`                 | Ultra       | $200  | Max 20x  | None once the account is **verified**. An unverified (new) Ultra account keeps a temporary 5-hour cap until it is verified |
| `unknown`               | (as stated) |       |          | Not known                                                                                                                  |

Verification is automatic: Anthropic decides it from the account's account and payment history.
No Agent Harbor action asks for it, and no Agent Harbor surface offers to.

**Absent is a state of its own.** An account's 5-hour limit is now in one of three states, and no
surface may read one as another:

- **present**: the provider enforces a 5-hour limit, and the 5-hour window is read as before;
- **absent**: the provider enforces no 5-hour limit for this account. This is not 0 % used (a
  reading of a limit that exists), not 100 % used or depleted (a limit that holds), and not an
  unknown or stale reading (a limit nobody has read lately). An absent window has no share, no
  bar, no marker, no ETA and no reset;
- **unknown**: no evidence either way. This is the default for every account. It renders exactly
  as before AL48: a 5-hour window, when the account has one, is shown and read as present.

The default is never absent. A 5-hour limit is read as absent only on the positive evidence below,
never because a reading lacks a 5-hour window. Many readings cover only some windows: a header
family, a DOM page with one meter, a partial body. A missing 5-hour window in such a reading is
the "missing window in a partial reading" case, and it changes nothing.

##### Representation: a marker row, not a new window kind

The evidence is stored as a **5-hour-limit marker row** in `account_limit_windows`. A marker row has
`window_kind` `other`, `scope` `five_hour_limit/api` or `five_hour_limit/page` (one per signal,
below), `label` `absent` or `present` (the verdict), status `ok`, and no `used_percent`, `used`,
`limit_value`, `unit`, `reset_at_ms` or `window_seconds`. `source`, `source_detail`, `device_id`
and `observed_at_ms` are those of the reading that carried the evidence, which gives the verdict
its provenance and its as-of time (`ah_account_limits::five_hour_limit`:
`FIVE_HOUR_LIMIT_API_SCOPE`, `FIVE_HOUR_LIMIT_PAGE_SCOPE`, `is_five_hour_limit_marker`).

Why a marker row, and not one of the two alternatives:

- **Not a new `status` such as `not_applicable` on the `rolling_5h` row.** The `status` and
  `window_kind` `CHECK` constraints of migration `20261021000100_account_limits` would need a
  table rebuild on SQLite. A device, a server or a client of an earlier build would refuse or
  render the unknown value wrongly. Worse, the `rolling_5h` row's merge instance is keyed by its reset
  time: a row with no reset is `NO_INSTANCE` ([Merge rule](#multi-device-synchronization)), so a
  "no limit" reading would lose to every older reading of the window.
- **Not a column of `account_credential_facts`.** The facts are per device, and they describe that
  device's stored credential. Whether Anthropic enforces a 5-hour limit is provider state of the
  account, the same on every device, like a window. The banked-reset row made the same choice
  ([Banked resets](#banked-resets), "Why a window and not a facts column").

As a window row, the marker inherits the rest with no new code path and no migration:

- the merge rule: kind `other` has no fixed period, so the newest observation wins;
- the history and its retention tiers;
- synchronization: AL15 to AL17 push and pull observations whatever their kind and scope, and a
  server that predates AL48 stores and synchronizes the row unchanged;
- the facts of observation: source, device and as-of time.

Deduplication compares the marker's `label` as it compares the banked-reset count
(`same_window_values`), so a flip reaches history and the other devices at once.

The wire stays backward-compatible. The REST server never serves a marker row in `windows`, as it
leaves out a `load/<reporter>` row. It serves the derived state as the new optional `five_hour_limit`
object instead ([REST API](#rest-api)). A client that predates AL48 never sees the marker. From
a current server it sees an absent account's windows without the superseded 5-hour row (below),
so it shows "no 5-hour window" (`-`), never a stale or bogus 5-hour share. One mixed-version case
remains: a current device that synchronizes to a server older than AL48. That server serves the
marker as an ordinary `other` window, labelled `absent` or `present`, with no share and no reset,
and it serves no `five_hour_limit`, so the account reads as before AL48. The bars, the order and
the availability do not read `other` windows, and a marker never reaches 90 % for a
notification. A current client also leaves a served marker out of every window it shows or reads
(`dense::shown_windows` on the CLI and the TUI, `windowsInForce` in the view model). Only a client
as old as that server lists it, as an `other` window with its label and no value.

A sender-side guard was considered and not built: the device would omit markers from its pushes
until the hub's `accepted` (AL39) advertised AL48. The device learns that only from an
acknowledgement, after its first batch, and a batch is acknowledged as a contiguous range of
`local_seq`, so omitted markers would be acknowledged without being stored. The hub would get them
again only from a later reading that appends history (a changed verdict, or one every
`HISTORY_DEDUP_PERIOD_MS`), and the capability would have to be remembered across restarts. That
is more machinery than a cosmetic row on an old client warrants; upgrading the hub ends the case.

##### Recognizing a verified account: the two signals

Two signals carry the evidence. A signal yields a verdict only when its reading covers the
account's account-wide windows. Otherwise the signal yields none.

(a) **The usage API body** (marker scope `five_hour_limit/api`). These are the body of
`GET /api/oauth/usage` (proxy `proxy_body`, collector `provider_api`) and the claude.ai in-page
`GET /api/organizations/{org_uuid}/usage` that the browser collector's JSON route reads
(`browser_page`). Both have the one layout of [Provider sources](#provider-sources). The existing
fixtures show the 5-hour limit twice in that layout: as the `five_hour` member, and as the
`limits[]` entry of `kind` `session` (`anthropic.oauth_usage/v1.json`). From that layout:

- **present**: `five_hour` yields a window (a share or a reset, the idle `{utilization: 0,
resets_at: null}` included), or `limits[]` holds an entry whose `kind` is `session`;
- **absent**: `five_hour` is missing or `null`, `limits[]` is present as an array and holds no
  entry of `kind` `session`, and `seven_day` yields a window (the body reads the weekly limit,
  so it is not an empty or partial answer);
- **no verdict**: anything else. One example is a body with `five_hour: null` and no `limits[]`,
  the shape a body had before `limits[]` existed.

How a verified account's body really represents the missing limit is **not known**. It might
omit `five_hour`, send `null`, drop the `session` entry from `limits[]`, keep that entry with
another `severity` or `is_active`, or add a member no fixture shows. [Open Question 25](#open-questions)
asks for it, and the rule above is the only one this version applies (**U**). No field name or
value beyond those the fixtures show is read. A body of a shape the rule does not know yields no
verdict, and its windows are recorded as before.

⚠ **A body with only `limits[]` (AL50, implemented; U).** AL50 reads a body that has neither `five_hour`
nor `seven_day` through its `limits[]` ([Provider sources](#provider-sources), "The usage JSON
with only `limits[]`"). The rule above applies to such a body unchanged, and it is consistent:

- a `session` entry is 5-hour evidence, so the body reads **present**;
- without a `session` entry it yields **no verdict**, never absent, because the absent case needs
  `seven_day` to yield the weekly window, and such a body has no `seven_day`. A `weekly` entry
  of `limits[]` is a weekly window, but it is not `seven_day`;
- an empty `limits[]` yields no verdict and no window.

So a limits-only body can flip an `absent` state back (step 3: a body's 5-hour reading) and can
never make one. Before AL50 the code checked for any account-wide weekly window rather than
`seven_day`'s (`anthropic_five_hour_verdict`), which would have read such a body absent once
`weekly` entries map; AL50 narrowed the check to the stated rule (the absent case needs the
account-wide weekly window labelled `seven_day`), and `test_al50_a_limits_only_body_never_reads_absent`
fails on the old check.

(b) **The claude.ai Settings > Usage page** (marker scope `five_hour_limit/page`): the page's
"Current session" bar. The browser collector reads the page's DOM meters only when the in-page
JSON route is not there ([Rank 4: browser pages](#rank-4-browser-pages)). Its
`claude_dom_meters_v1` capture is the page-structure signal:

- **present**: a meter of the 5-hour length (the "Current session" bar, an account-wide
  `rolling_5h` window). The bar means the account is still 5-hour limited: a Pro or Max account,
  or an Ultra account under its temporary cap;
- **absent**: no 5-hour meter, at least one account-wide weekly meter, and no meter of a length no
  window kind names (an `other` window). The page drew its limits, and the session bar was not
  among them. Per the announcement, this is a verified account;
- **no verdict**: anything else. One example is a capture with only per-model meters. Another is a
  meter of an unrecognized length beside the weekly one: it could be the session bar drawn with
  another length, so the capture has not shown that the bar is missing.

The agent-screen collector's Claude `/usage` screen (titles `Current session`, …) is not a signal.
A "Current session" line it reads is a 5-hour window, which counts as present evidence like any
5-hour window (below). Its absence says nothing, because a screen that did not render the line
and a parser that did not find it look the same.

The headers carry no signal either. `anthropic-ratelimit-unified-5h-*` produces a 5-hour window.
With no marker it is present evidence like any other 5-hour window. Against an `absent` verdict
it is weaker evidence than the two signals, and it flips the verdict back only when it says the
window is limited (step 3 below). Their absence is a partial reading.

##### The served state, its precedence and its flips

`ah_account_limits::five_hour_limit_state(api, page, five_hour_window)` derives the state
when the server reads the rows. The state is never stored. Its inputs are the latest `api`
marker, the latest `page` marker, and the account's account-wide `rolling_5h` row (the newest
5-hour reading from any source and device: its `observed_at_ms`, whether it was read from
response headers, and whether its status is `limited`; `FiveHourReading`):

1. **The deciding marker.** (a) is preferred, because it is the provider's own data. With only one
   marker, that one decides. With both, the `api` marker decides unless the `page` marker is
   strictly newer. When the newer `page` marker agrees with the `api` one, it decides. When it
   says **present** and the `api` marker said absent, it decides: the 5-hour bar reappeared. When
   it says **absent** and the `api` marker said present, the signals **disagree**.
2. **Disagreement is conservative.** The state is `unknown` with reason `signals_disagree`. That is
   never absent: the 5-hour window, when there is one, is shown and read as before.
3. **Absent, and flipping back.** A deciding `absent` holds only while no 5-hour window that can
   flip it was observed after it. A `rolling_5h` reading observed strictly after the deciding
   marker flips the state back to `present` when it comes from a body, a page meter or an
   agent's screen. A reading from response headers (`is_header_reading`: source `proxy_header`,
   the proxy and the quota probe, or a `source_detail` naming a header family, the
   `ah credentials verify` probe) flips it back only when its status is `limited`: the provider
   refused requests on the 5-hour window, so a 5-hour limit exists. A newer `present` marker
   flips it back too, since it decides by step 1. So the state flips back on any new evidence
   of a 5-hour limit except an unlimited header reading.

   **Why headers cannot flip it alone (decision, Open Question 25).** Whether the unified 5-hour
   headers keep coming on a verified account's responses is not known. If they do, and could
   flip the verdict, every response through the proxy would flip the state back to present and
   the next usage-API reading would flip it to absent again: the 5h cell would alternate
   between a bar and "No 5h cap" with the account's traffic, and the order would move the
   account between two scores. A header reading is the weaker source: it describes one
   response's rate-limit bookkeeping, while the usage API and the page are the provider's own
   statement of the account's limits. So the dashboard keeps the verdict of the stronger source
   until that source says otherwise, or until a header reports the window refusing requests.

   The failure mode this accepts: an account that regains a 5-hour limit, read only through the
   proxy's headers, is shown as having none until the next usage-API or page reading (each
   collection, or Claude Code's own `/api/oauth/usage` call through the proxy), or until the
   window refuses requests. The headers keep recording the superseded 5-hour row meanwhile, so
   nothing is lost when the state flips back.

4. **What flips it to absent.** Only a deciding `absent` marker newer than every 5-hour window of
   the account. A later reading with no 5-hour window flips nothing. That covers a header-only
   response, a partial body, and a page that drew no meters.
5. **No marker.** The state is `present` when the account has an account-wide `rolling_5h` window,
   else `unknown` (reason `no_evidence`).

When the state is absent, the account-wide `rolling_5h` row is superseded. The row stays in the
store and its history, but nothing serves it or reads it. The server leaves it out of the
account's `windows`, of the availability and its held-window rule, and of `pacing`, `limit_eta`
and every order. The server serves (`AccountFiveHourLimit`):

```text
five_hour_limit = {state: present | absent | unknown,
                   reason?: no_evidence | signals_disagree,
                   verified: true | false | null,
                   evidence?: {signal: usage_api | usage_page | window, verdict: present | absent,
                               source, source_detail?, observed_at_ms, device_id}}
plan            = {tier: pro | max | ultra | unknown, label: "Pro" | "Max" | "Ultra" | <as stated>,
                   raw_tier?}
```

**`verified`** is `true` when the state is absent: per the announcement, only a verified Ultra
account has no 5-hour limit. It is `false` when the state is present and `plan.tier` is `ultra`,
because an Ultra account with a 5-hour limit is still under its temporary cap. Otherwise it is
`null` (unknown): verification changes nothing visible on Pro or Max, so it cannot be observed
there. Its provenance and as-of time are `evidence`. `five_hour_limit` and `plan` are served for
`anthropic` accounts only. The other providers omit both, and their 5-hour windows are read as
before.

ChatGPT Pro already reports no 5-hour limit (see Credentials-Management.md § "Provider structure,
as far as documents settle it"). Nothing marks it, because it simply never has a `rolling_5h`
window. Extending the marker to it is not part of AL48.

**`plan.tier`** is read from the account's plan string, `plan_tier`
(`ah_account_limits::ClaudePlanTier::of`):

| `plan_tier` as stored                                           | `plan.tier` | Label              |
| --------------------------------------------------------------- | ----------- | ------------------ |
| `pro`                                                           | `pro`       | Pro                |
| `max_5x`, `default_claude_max_5x`                               | `max`       | Max                |
| `max_20x`, `default_claude_max_20x`, `ultra`                    | `ultra`     | Ultra              |
| `max` (Claude's `subscriptionType`, which spans both Max plans) | `unknown`   | Max or Ultra       |
| anything else, or none                                          | `unknown`   | as stated, or none |

`ultra` is listed because it is the announced name. Whether a renamed `subscriptionType` will read
`ultra` is not confirmed (Open Question 25); the mapping costs nothing if it never does. Both
`ultra` and `default_claude_max_5x` are **assumptions** with no fixture behind them: the first is
the announced name, the second the counterpart of the fixtures' `default_claude_max_20x`. The stored
credential's `rateLimitTier` (`default_claude_max_20x` in the existing fixtures) tells the two Max
plans apart. So the facts derivation stores `max_20x` or `max_5x` as `plan_tier` when
`subscriptionType` is `max` and `rateLimitTier` is one of those two values
([`account_credential_facts`](#account_credential_facts-expiry-and-health-latest-per-account)).
Account selection does not read `plan_tier`.

**`plan` and AL31's `subscription`.** The two never describe the same account. `subscription` is
served only for a limit provider with a modelled subscription family
(`ah_subscriptions::account_plan::plan_view`: Grok, MiniMax and the others it lists), and that
list has no `anthropic` family. `plan` is served only for `anthropic` accounts. Both are read from
the same `plan_tier`, which stays served unchanged beside them. A surface shows the subscription's
`Family · Tier` when it is served, else the `plan.label`, else the raw `plan_tier`
(`dense::plan_label`, the view model's plan line). If an `anthropic` subscription family is ever
modelled, its tier names must be this table's, and the precedence above keeps one plan line.

##### Pacing, the ETA and the orders when the 5-hour limit is absent

**The weekly window is the sole binding.** For an account whose state is absent:

- **The underutilization score** is computed on the account-wide weekly window with the same
  arithmetic, `u/e` over that window: `u = W.used_percent / 100`, `L = W.window_seconds × 1000`
  (else 7 days), `e` the elapsed share floored at one minute and clamped at 1. The served `pacing`
  says so with `basis: "weekly"`. `basis` is omitted, or `rolling_5h`, for every other account,
  and a server that predates AL48 omits it. `used_fraction` and `expected_fraction` are the weekly
  window's.
- **Ranking.** Weekly-scored accounts are ranked **on the same scale** as 5-hour-scored ones,
  interleaved by score. Both scores are the same pace ratio, the share used over the share
  elapsed of the window that binds the account. Below 1 means headroom against the binding limit,
  whichever window that is. Ties still fall to `account_id`. An absent account without a usable
  weekly reading is `unknown`, ordered as before.
- **Depletion.** Such an account is depleted only when its weekly window is (`depleted_window:
weekly`). In AL45's depleted groups it can only be **weekly-depleted**, and never in the
  5h-depleted group, whatever the superseded 5-hour row read. A verified account whose weekly
  window is depleted is ordered among the weekly-depleted accounts by its weekly reset.
- **The ETA** is the weekly window's only: `limit_eta.rolling_5h` is omitted.
- **The other orders.**
  - By provider: the tiers are AL45's. The account falls in the weekly-depleted tier or the
    weekly-remaining tier, which read only the weekly window.
  - Nearest reset: the weekly reset and any scoped window's. The superseded 5-hour reset is not
    one.
  - Soonest available: the peak used share leaves the superseded row out.
  - Alphabetical and account age: unchanged.
- **Absent is never 0 or 100.** No rule reads the superseded row's share as a reading, and no rule
  reads the absence as a 0 % or a 100 % share. The pace marker, the "under" and "over" words, the
  presumed reset and the held-window rule all skip it.

An `unknown` state, `signals_disagree` included, changes none of the above. The account is paced
on its 5-hour window as before AL48.

The shared vectors `tests/fixtures/pacing/five_hour_limit_vectors.json` carry the state per
account (`five_hour_limit`, null for a server that predates AL48), and each account's expected
pacing, ETA, depleted group, plan and 5h cell, with both orders. Rust (`pacing_with`,
`limit_etas_with`, `depletion_key_with`, `dense::sort_accounts`) and the view model (`pacingOf`,
`limitEtaOf`, `depletionKeyOf`, `compareAccounts`) are checked against them in lockstep. The
file's `derivation` cases check the Rust rule that derives the state from markers. The clients
read the served state and never derive it.

##### The cell, on every surface

The 5h cell **adapts**. It is still the same column of the one dense table, in the same place,
under the same header ([One adaptive layout](#one-adaptive-layout-operator-principle-2026-11-02)):

- **WebUI:** for an absent account the 5h cell holds the text **"No 5h cap"**. Its accessible
  name and hover sentence are "No 5-hour limit: verified account; the weekly limit is the only
  one". It has no bar, no ideal-burn marker, no percentage and no ETA line. The Resets-in cell's
  5-hour side is a dash. The plan line of the Account cell reads `Claude · Ultra` (the
  `plan.label`; `Claude · Max or Ultra` for a bare `max`). The row detail says "Verified: no
  5-hour limit (usage API, 12m ago)" from `evidence` (`usage_page` reads "usage page", `window`
  "5-hour reading", a signal this version does not know "other signal"; an absent limit not
  served `verified: true` says "5-hour limit: none (…)"; the CLI and the TUI use the same words
  and rule, each with its own age format), and the pace line says "Pace: 0.40× ideal pace (weekly)" in place of "5h
  pace: …".
- **TUI** (the `ah tui` limits page): the 5h column draws `no 5h cap` in place of the bar.
- **CLI** (`ah account-limits` and `ah credentials status`): the 5H cell reads `no 5h cap`, and
  the plan uses the same labels.
- `--json` and REST carry `five_hour_limit` and `plan` as served.

When the state is `unknown` with `signals_disagree`, the cell is the 5-hour bar as before, and the
detail says "5-hour limit: signals disagree".

##### Capacity and selection (a note for account selection)

A verified Ultra account binds only on its weekly limit, so it has more burst capacity than an
account capped every five hours. It is the better choice for heavy or parallel sessions, as long
as its weekly share allows. The account-limits dashboard only shows this (AL-AREQ8): it changes no
selection behavior. Two selection paths read the account-wide `rolling_5h` window and should
treat an absent limit correctly:

- the free-capacity pick of a host-home launch (`ah <agent>`'s `auto` account resolution through the
  Multi-Account Selection Policy);
- the low-5h and round-robin pick of `ah accounts rotate` (`pick_claude_account`).

A superseded 5-hour row must not be read as a remaining 5-hour share, and an absent limit is not
a 0 % (fully free) or 100 % (exhausted) window. The `five_hour_risk` term and the 5-hour admission
stage do not apply to an absent window, and the weekly terms bind alone.

☐ **Implemented by AL52 (operator, 2026-11-04; planned).** The operator decided that this
campaign implements the note, as rule **AL48-SEL**
([Credentials-Management.md § AL48-SEL](Credentials-Management.md#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52)),
under the conditions agreed with the credential-acquisition campaign: a separately labelled rule,
independent of and ahead of the pending OD-5 and OD-10; the entitlement stage and the
banked-reset supply rules first, so an `absent` state never re-admits an account they exclude;
and its open choices in a decision table of its own, proposed for the operator. The rest of the
paragraph below describes the state before AL52.

⚠ **As implemented (AL52, 2026-11-05).** For an account whose 5-hour state is `absent`,
`score_account` gives `five_hour_risk` 0 and the held-limit rule leaves the superseded `rolling_5h`
row out, after the hard exclusions; `present` and `unknown` read as before. `ah accounts rotate`
ranks it on its weekly terms and prints `no 5h cap` (`--json`: `fiveHour` null, `fiveHourLimit`
`absent`). The selection input is derived from the stored markers by `five_hour_limit_state`, as
this spec serves it. The multi-slot preference and a different cap (rows 2 and 3 of the AL48-SEL
decision table) are not built, the five-hour admission stage still has no code, and pacing is not
adopted by selection. Details:
[Credentials-Management.md § AL48-SEL, As implemented](Credentials-Management.md#al48-sel-as-implemented-al52).

That policy belongs to the credential-acquisition and account-selection campaign. The proposed
text is appended to [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy),
marked as proposed by AL48. The routing issue is
`issues/2026-11-03-account-selection-reads-a-verified-ultra-accounts-superseded-five-hour-window.org`.
This campaign changes none of that campaign's code.

#### What happens to the `accounts.toml` snapshot

Serves: AL-AREQ1; compatibility with
[Credentials-Management.md](Credentials-Management.md).

- **One-time import (AL1).** On the first daemon start after the migration,
  each account's `telemetry.rate_limits` is imported as one observation with
  `source = legacy_accounts_toml`. Its `window_kind` comes from
  `window_seconds`: 18 000 maps to `rolling_5h`, 604 800 to `weekly`, and
  anything else (including none) to `other`. `plan_tier` goes to
  `account_credential_facts`. The import is idempotent. It is keyed by
  `(account_id, observed_at)`, so a re-run inserts nothing. The observation
  id is derived from that pair (`ObservationId::derived`), so a re-run
  computes the same ids and the store's replay check records nothing. The
  import only reads `accounts.toml`. It runs on every daemon start rather
  than behind a marker, so until AL9 a snapshot that an existing writer
  replaced since the last start (a new `observed_at`) is a new snapshot
  and is imported once too; it is merged like any other observation, at
  the lowest source rank.
- **Until AL9, both are written.** From AL1 to AL9 the existing writers keep
  writing `telemetry.rate_limits`, and the dashboard reads only the store.
  The dashboard surfaces (AL3-AL5) therefore do not depend on the selection
  rewrite.
- **Writers move (AL9).** `ah credentials refresh-usage` and every collector
  write only to the store. `record_usage_observation` remains for the
  `UsageRecord` conversion, but it targets the store, and it no longer
  writes `telemetry.rate_limits`.
- **Readers move (AL9).** Every reader of `telemetry.rate_limits` reads
  from a `LimitSnapshotSource` trait backed by the store:
  - `score_account` and the M11 planner: `weekly_pressure` and
    `new_window_bonus` read the account-wide `weekly` window, and
    `five_hour_risk` reads `rolling_5h`. A window's unused share comes from
    its counts, else from its `used_percent` when it reports only a
    percentage ([Credentials-Management.md](Credentials-Management.md)
    § Multi-Account Selection Policy, "Window inputs");
  - the proxy's `cached_rate_limits`: the window whose limit holds longest
    (`latest_held_window`, the rule `availability` uses), read from the
    daemon database the session binding names. The launcher names it
    whenever it exists, also for a launch without a daemon session row,
    and the read needs no device id;
  - `plan_quota_from_rate_limits` (`session_cost.rs`) and
    `compute_remaining_quota` (`agent/credential_selection.rs`): the window
    each reads today, chosen explicitly;
  - `ah credentials verify --json`: its `usage` object.

  `RateLimitInfo` stays as the trait's per-window value type, so the
  scoring code changes only where it chooses which window to read. Removing
  the field from `accounts.toml` before synchronization exists (AL16) loses
  nothing on other devices, because no other device reads it (see
  [Current state](#current-state)).

- **The field remains readable.** `HealthTelemetry::rate_limits` keeps its
  serde default, so older files still parse. After the import, the daemon
  removes each recorded `rate-limits` table from `accounts.toml`
  (`clear_imported_snapshots`). Other processes write the file concurrently,
  so the removal is a format-preserving edit that holds the registry lock
  across its read and its write: every other byte stays as it was,
  including comments and fields a newer build wrote, and a save that lands
  meanwhile is never overwritten. A snapshot replaced since the import read
  it is kept for the next start, and a re-run changes nothing. Since nothing
  writes the field any more, a saved registry has no `rate-limits` table.
  Fields that are not usage (`last_verified`,
  `expires_at`, `consecutive_failures`, `next_verify_after`) stay in
  `accounts.toml`, because selection's hard exclusions read them
  synchronously. Their values are _copied_ into
  `account_credential_facts` so that they synchronize.

### Collectors

Serves: AL-AREQ1, AL-AREQ3, AL-AREQ7.

Collectors are ranked by cost. A more expensive collector runs only when no
cheaper one has produced a fresh observation for that account.

| Rank | Collector         | Cost                                                 | Runs                                                    |
| ---- | ----------------- | ---------------------------------------------------- | ------------------------------------------------------- |
| 1    | **Proxy headers** | Free: already in the response                        | On every response through `llm-api-proxy`               |
| 1    | **Proxy bodies**  | Free: the agent made the call                        | When an agent's own usage call passes through the proxy |
| 2    | **Provider API**  | One small authenticated HTTPS call; no inference     | By the scheduler                                        |
| 3    | **Agent output**  | Free, but low fidelity                               | When an agent prints a limit message                    |
| 3    | **Agent screens** | A headless agent process; no inference               | By the scheduler, paced, as a fallback                  |
| 4    | **Browser page**  | A headless browser session on the account's profile  | By the scheduler, paced, as a fallback                  |
| 5    | **Quota probe**   | One minimal inference request: spends a little quota | Setup-token Claude accounts only, bounded (AL25)        |

All collectors implement one trait in `ah-account-limits`. The caller (the
scheduler or the manual-refresh path) reads the registry and passes the
collector an `AccountRef` holding only what one call needs: the account id,
the limit provider, the account-bound request headers that
`provider_headers` builds, and the access credential's expiry. It never
passes a refresh token, so a collector has nothing to refresh with.

```rust
#[async_trait]
pub trait AccountLimitCollector: Send + Sync {
    fn id(&self) -> CollectorId; // e.g. "anthropic.oauth_usage"
    fn rank(&self) -> CollectorRank;
    fn supports(&self, account: &AccountRef) -> bool;
    /// The host its calls go to, for the per-host cap.
    fn host(&self, account: &AccountRef) -> String;
    /// The requests one collection sends to that host (default 1; Code
    /// Assist: 2). The per-host cap takes this many slots.
    fn calls_per_collection(&self, account: &AccountRef) -> usize;
    /// The windows a collection produces, for rule 5 (empty: never skipped).
    fn expected_windows(&self, account: &AccountRef) -> Vec<(WindowKind, String)>;
    /// Never logs in, never prompts, never opens a visible window.
    async fn collect(&self, account: &AccountRef, ctx: &CollectContext)
        -> Result<CollectedLimits, CollectError>;
}
```

`CollectedLimits` holds window observations, optional credential facts and
the provider's throttling hints (`Retry-After`). `CollectError` is a typed
error:

- `SignedOut`
- `Invalid`
- `Throttled { retry_after }`
- `Drift { surface }` (the existing `USAGE_DOM_DRIFT` generalized)
- `Unsupported`
- `CredentialExpiredAwaitingAgentRefresh`
- `Transport`

The provider response body never appears in an error. The parsers are pure
functions over `(headers, body)`. Each has a fixture-driven unit test, so a
provider's format change is a one-file fix.

#### Rank 1: passive recording in the proxy

The proxy already sees every provider response, and already knows the
account it injected:

- `ProviderCredentialState.active_account_name` (`proxy.rs`);
- the session binding sent with `/prepare-session` (`SessionAccountBinding`
  in `rate_limit_wait.rs`, which also names the daemon database path);
- `UpstreamCredential::account_name()` in remote mode
  (`src/remote/injection.rs`).

**Headers.** On **every** response, successful or not, except one that
refused the credential (a `401` or `403`, AL-INVALID-FIX), the proxy runs
`ah_account_limits::headers::parse_limit_headers(provider, headers, now_ms)`
(`now_ms` anchors the relative resets). Each observation also carries
`request_elapsed_ms`, the time from when the proxy sent the request upstream
to when it read the answer's headers (AL57; the merge key's evidence time),
read from one monotonic clock and never below zero; left out when it exceeds `MAX_REQUEST_ELAPSED_MS` (one hour). It calls this after
`capture_response_headers` (`proxy.rs`) in base-URL mode, and in the MITM
paths of `mitm.rs` (`handle_http11_request` and `handle_h2_request`, where
`response.headers()` is read, and the WebSocket upgrade response). A
refused response is skipped because a `proxy_header` row is read as proof
that the provider accepted the credential (§ `account_credential_facts`,
"Later evidence overrides a verdict"); nothing else needs its headers: a
`403` permission error to a valid credential (a model or an endpoint its
plan does not include) loses at most one reading, and the next accepted
response carries the same account windows. The parser handles these
header families:

- **Anthropic unified (subscription):**
  - `anthropic-ratelimit-unified-5h-utilization` and `-5h-reset` map to
    `rolling_5h`.
  - `-7d-utilization` and `-7d-reset` map to `weekly`.
  - `-<w>-status` (`allowed`, `allowed_warning`, `rejected`) maps to
    `status`.
  - `-overage-utilization`, `-overage-reset` and `-overage-status` map to
    `overage`.

  - `-7d_oi-utilization` and `-7d_oi-reset` (Claude Code's
    `seven_day_overage_included`) map to `weekly` with scope
    `overage_included`.
  - `-<w>-surpassed-threshold` is kept as the `warning` threshold.

  `-utilization` is a **fraction from 0 to 1**, and `-reset` is Unix
  **seconds** (**C**, from the Claude Code 2.1.300 bundle: `RS()` reads the
  four families `[five_hour,5h]`, `[seven_day,7d]`,
  `[seven_day_overage_included,7d_oi]` and `[overage,overage]` with
  `Number()`, and `rn()` renders `Math.round(utilization*100)`; its
  early-warning fixture writes `-reset` as `Date.now()/1000 + hours*3600`).
  The parser stores `used_percent = utilization * 100`. It rejects a value
  outside `[0, 1.5]` (over 1 is possible while a limit is exceeded) rather
  than guess, and AL2's live step confirms the scale against `/usage`. A
  window whose utilization is rejected is dropped, unless its `-status` is
  `rejected`: that statement does not depend on the scale, so the window is
  kept without a `used_percent`.

  Claude Code also receives labels outside these four (`slow-budget`, its
  lower-priority allowance, and `grace-5h`). Such a label becomes an `other`
  window scoped by the label, and only an explicit `-status` sets its
  status: what its utilization means is unknown, and a spent lower-priority
  allowance refuses no request. `-status` values other than `allowed`,
  `allowed_warning` and `rejected` (such as `-slow-status: active`) are
  ignored.

- **Anthropic API key:** `anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-{limit,remaining,reset}`
  maps to `per_minute`, with scope `requests`, `tokens` and so on.
- **Codex:** `x-<limit_id>-{primary,secondary}-{used-percent,window-minutes,reset-at}`.
  `limit_id` defaults to `codex`. The kind comes from the window minutes, and
  the scope from `x-<limit_id>-limit-name` when it is not `codex`.
  `x-codex-credits-{has-credits,unlimited,balance}` maps to `credits`.
  Source: `parse_rate_limit_for_limit` in
  `third-party/codex/codex-rs/codex-api/src/rate_limits.rs`. The older
  `-reset-after-seconds` stays accepted; `limit_reset.rs` already reads both.
- **OpenAI API and other OpenAI-compatible APIs:**
  `x-ratelimit-{limit,remaining,reset}-{requests,tokens}` maps to
  `per_minute`. The reset is a Go-style duration such as `6m0s`, so
  `reset_basis = relative`.

`classify_upstream_fault` keeps its job on faults. AL2 refactors it so that
it and `parse_limit_headers` share one header table, which prevents the two
from drifting.

**Bodies.** The agents themselves call their providers' usage endpoints:

- Claude Code's `/usage` calls `GET https://api.anthropic.com/api/oauth/usage`.
- Codex polls `GET https://chatgpt.com/backend-api/wham/usage` every 60 s,
  and more often near its limit (`rate_limit_refresh_interval` in
  `third-party/codex/codex-rs/tui/src/chatwidget/rate_limits.rs`). A
  `chat.openai.com` base URL gets the same path, and is matched too.
- Gemini CLI calls `POST …/v1internal:retrieveUserQuota` when its cached
  quota is older than 30 s (`refreshUserQuotaIfStale` in
  `third-party/gemini-cli/packages/core/src/config/config.ts`).
- AL14 also matches `GET https://api.github.com/copilot_internal/user` and
  `GET https://openrouter.ai/api/v1/key`, the endpoints of its collectors.
  No agent of the registry is known to call either (Cline, which is not
  one, calls the OpenRouter one), so these matches are unconfirmed sources
  (§ Coverage); a response one passes is parsed like the collector's.

These calls already pass through the MITM proxy when capture is on. When
the request path matches one of the usage paths in the provider table
below, the proxy parses the response body with that provider's parser and
records `source = proxy_body`. This is the cheapest high-fidelity source:
the agent has already paid for the call. A body is parsed in memory, and
only the derived window fields are kept.

The parsers are `ah_account_limits::bodies` (AL8; the AL12 collectors
reuse them with `source = provider_api`). A call is matched by host,
method and path, ignoring the query string (Claude Code also calls
`/api/oauth/usage?at_wall=1&skip_spend=1`). Only a 2xx response is read,
after undoing its `Content-Encoding` (`gzip`, `deflate`, `br`, `zstd`) up
to 1 MiB decoded, a bound enforced while decoding (a zstd frame may declare
at most the 8 MiB window RFC 8878 sets for HTTP). A body whose shape differs
from the provider table's yields `Drift` and records nothing. A body of
another provider's endpoint than the session's agent uses is not attributed
to the session's account.
The windows are attributed as the limit headers are (the rewriter's active
account, else the launcher's account).

**Sink.** The proxy writes observations through an `AccountLimitSink`
trait, with three implementations:

- **(a) Direct write to the daemon database (AL2).** Used when the session
  binding names the database and this device's id (`device_id`, which
  `ah agent start` adds to the binding), and the launch names the agent.
  This is the same path `SessionAccountLedger` uses
  (`Database::open_sqlite_path` in `rate_limit_wait.rs`). A MITM capture
  process has no session binding; its launcher passes the same three facts
  as `raw-tls-mitm-launch --account-limits-database`,
  `--account-limits-device-id` and `--account-limits-agent`. Every
  capture-wrapped launch on the host (the `ah <agent>` launchers and
  `ah agent start`) enables the recorder this way (AL2b), and names the
  stored account whose credential it projected into the agent's home, named
  or selected, with `--credential-account`, so that its observations are
  attributed to `<agent>:<account>`. A launch that projects no stored account
  (environment credentials or the host login, or an implicit account whose
  credential is unreadable; a `--home-isolation host` launch projects its
  account into an AH-owned projection home and records it), for which no daemon database exists or no
  device id resolves, or whose wrapper runs in a sandbox, devcontainer or VM
  (where `daemon.sqlite` is hidden or absent) passes none of these options
  and records nothing rather than guess; a sandboxed launch records through
  sink (b) instead (AL2c). Before it exits, `raw-tls-mitm-launch` waits a
  bounded time (2 s) for the recorder's outstanding writes, so the last
  response of a one-prompt session is kept.
- **(b) A bounded in-memory buffer (AL15).** Used when no database is known.
  The proxy flushes it to the daemon's
  `POST /api/v1/account-limits/observations:batch` on its loopback session
  listener, authenticated with the session token. When the buffer is full,
  the oldest observations are dropped and counted. A capture wrapper that
  runs inside a sandbox (the default `ah <agent>` launch) records this way
  (AL2c): `daemon.sqlite` stays hidden from it, and before it enters the
  sandbox the launch asks the daemon, over the control socket and only as an
  attested unsandboxed peer, for a session capability token that grants no
  data source and names the accounts the session may record, plus the
  listener's URL. The wrapper gets both as `--account-limits-ingest` and two
  environment variables (never argv), removes them from its agent's
  environment, and reaches the listener as the sandbox reaches it for
  `AH_DAEMON_SESSION_URL` (SDS5): on Linux through the slirp uplink as a
  per-port exception, on macOS only when the profile allows the network. A
  devcontainer or VM launch, which has no route to this host's session
  listener, records nothing. The token lives no longer than the launch
  needs it: on Linux, where the launcher waits for its sandbox, it is bound
  to the launcher's control connection, which the launcher holds until the
  sandbox exits and the daemon revokes the token when that connection
  closes (as it revokes a connection-bound GUI token); on macOS, where the
  launcher `exec`s into Seatbelt and cannot hold a connection, it expires a
  day after minting. A batch the listener refuses for good (a `4xx` other
  than `408` or `429`) is dropped from the buffer and counted rather than
  retried, so it never holds back the session's later observations.
- **(c) The server ingest endpoint (AL17).** Used by the remote proxy
  (`serve-remote`). It authenticates with its proxy service token, extended
  with an `account-limits:write` scope. The remote proxy keeps the windows
  it parses in an in-memory limit book that its own account selection and
  wait-out read
  ([Remote-LLM-Proxy-Account-Selection.md § Telemetry and health](Remote-LLM-Proxy-Account-Selection.md#telemetry-and-health),
  decision Q38), and hands the same windows to the server.

  **As implemented (AL17).** A `serve-remote` linked to a server
  (`--token-verifier server:<URL> --server-service-token-file <FILE>`)
  reports the windows of every response it serves, except one that refused
  the credential, through the bounded buffer of sink (b)
  (`IngestBufferSink::with_poster` over `remote::ServerClient`) to the
  server's `POST /api/v1/account-limits/observations:batch`, with the
  service token it introspects and registers with. The server stores them
  under the device `proxy:<service token id>`: the token that pushes the
  proxy's registration (`llm_proxy_registrations.service_token_id`) is the
  proxy's identity, so "registration id" in § Multi-device synchronization
  is that token's id. The token is minted with the scope by
  `ah servers proxy service-token mint --scope account-limits:write`; a
  token without it is refused `403`, the buffer drops and counts the
  batch as for any permanent refusal, and the proxy logs one warning naming
  the scope. The buffer numbers its observations from 1 in every process,
  and the server keeps a service token's device's numbers, so a restarted
  proxy's first batch is `409 local_seq_conflict`: the buffer moves every
  observation it holds above `resume_after_seq`, by one offset so their
  order is kept, numbers later ones after them, and posts again in the same
  flush (the gap the AL16 review recorded). The base-URL `proxy` keeps sink
  (a).

  **Delivery to the hub (LSM8-D14).** Posting on every response kept the
  buffer full against a slow hub and dropped the oldest observations (the
  issue of 2026-12-01 on the remote proxy's limit-observation buffer).
  `serve-remote` therefore gives sink (c) its own outbox; sink (b), the
  daemon's loopback, keeps the buffer described above.
  - **Coalescing.** The outbox keeps, per account, window kind, scope and
    reset instance (the readings the loss detector groups by reset time,
    `ah_credentials::unspent_loss`): the instance's first reading, its newest
    reading, and its first limited reading (and each later flip of
    `limited`). Any other reading of the instance is replaced by the newer
    one. A reset change starts a new instance, so the old instance's newest
    reading and the new one's first both stay. Two details keep that exact:
    the newest reading is kept apart for readings with and without a
    utilization (the detector's `u_end` reads only readings with one), and
    when the reset an instance reports drifts more than the detector's
    5-minute tolerance from the last reading kept for good, the reading
    before the drift stays too, so the delivered readings chain into one
    instance as every reading does. The loss detector reads the same windows
    from the delivered readings as from every reading.
  - **Cadence.** One flush task posts what is pending every 15 seconds,
    earlier once 200 observations or 1 MiB are pending, and within
    2 seconds of a limited flip, a reset change or a recorded binding
    (EWS10). Early flushes are rate-limited to one per 2 seconds, and the
    bindings sent are the newest per account, so a burst (a restart that
    re-binds hundreds of sessions) costs one post, not hundreds. A plain
    reading therefore reaches the hub up to 15 seconds after the response.
    The interval is `serve-remote --limit-observation-flush-secs <SECS>`
    (environment `AH_LIMIT_OBSERVATION_FLUSH_SECS`), default 15; a value
    below 1 is refused at start.
  - **Posts.** At most 500 observations and 1 MiB per post, one post in
    flight, each with its own 30-second timeout. A post that times out or is
    answered `5xx`, `408` or `429` is retried after 1 second, doubling to
    30 seconds; any answered post resets the wait. A
    `409 local_seq_conflict` renumbers the pending set as above.
  - **Bound and drops.** The pending set is bounded by observations and by
    bytes. When it is full, the oldest plain reading is dropped first; a
    first, newest-before-reset or limited reading only when no plain one is
    left. Each drop is counted in
    `ah_llm_proxy_ingest_dropped_total{reason="full_plain"|"full_transition"}`;
    the sum over `reason` is every dropped observation, as the unlabelled
    counter was before, so a dashboard's `rate()` keeps its meaning with a
    `sum`. The first drop of an episode is logged at warn level, and so are
    the drops whose count reaches a power of two.
  - **Kept across a restart.** The pending set and the next `local_seq` are
    kept in `limit-observations-backlog.json` in the state directory: written
    atomically, mode `0600`, on the usage feed's schedule (when changed, at
    most every 5 seconds), bounded like the pending set. The file holds
    account names: it is never logged, and never copied into a test fixture.
    At start the outbox posts the kept set first, in `local_seq` order,
    before any new observation; a re-post of numbers the hub already
    committed, with the same observation ids, is a replay the hub
    acknowledges. On `SIGTERM` the outbox flushes once, for at most
    5 seconds, and keeps the rest in the file.

Every observation names the account the proxy actually injected for that
response: `ProviderCredentialState.active_account_name` at the time the
request was sent. After a failover (`proxy.rs`, where the next permitted
alternate becomes `active_account_name`) that is not the session's
launch-time `associated_account`.

Sink failures are logged at debug level and never affect the proxied
request.

#### Rank 2: provider API collectors

These collectors run in the daemon and use the account's **stored**
credential from the registry. One rule is fixed: **a collector never
refreshes a rotating OAuth credential.** Refreshing would rotate the
refresh token and break the lineage of the agent that owns it. Routine
refresh is the agent's job
([Credential-Automation.md § Refresh Urgency](Credential-Automation.md#refresh-urgency-per-executor-reactive-first)),
and providers detect refresh-token reuse. So:

- if the stored access token has expired, the collector returns
  `CredentialExpiredAwaitingAgentRefresh`, and the scheduler falls back to
  the browser collector;
- long-lived issued tokens and static keys are used as they are.

Requests send the account-bound authentication headers that
`provider_headers` builds (`crates/ah-credentials/src/provider_headers.rs`:
`authorization`, `x-api-key`, `chatgpt-account-id`), plus the fixed
non-secret headers that the provider's own client sends to that endpoint
(for example `anthropic-beta: oauth-2025-04-20`). `provider_headers.rs`
holds no client-identification headers today, so each collector milestone
adds the ones its endpoint needs, cited to the client source. Nothing else
is sent. A `401` is `Invalid`; a `403` is `NoUsageScope` (recorded like
`Unsupported`, never a verdict on the credential, which may still serve
inference); a `429`, or a `503` with `Retry-After`, is `Throttled`.

A usage answer that names a plan (ChatGPT's `plan_type`, the Code Assist
tier from `loadCodeAssist`) is returned as credential facts. The scheduler
changes only the plan tier of this device's stored facts (every other
fact stays the one AL6 derived), inside the store transaction that
holds the row locked (`merge_credential_facts`), so a concurrent AL6
write is never overwritten with an older copy; the recomputation from
local metadata keeps a stored plan while the metadata names none and the
credential's kind is unchanged. The row has one `source`, so after a
recomputation the kept plan is attributed to `credential_metadata`
(recorded in the AL12b review).

The same answers carry the bankable resets (AL27, [Banked resets](#banked-resets)): the ChatGPT
collector records them from its one `wham/usage` call and makes no other. No collector sends
Codex's Luna Reserve opt-in (`x-openai-codex-luna-reserve`): the request builder drops it from
the fixed and the account-bound headers alike (`api_collectors::CODEX_LUNA_RESERVE_HEADER`).

#### Rank 3: agent output

Serves: AL-AREQ1, AL-AREQ3, AL-AREQ6, AL-AREQ9, AL-AREQ10, AL-AREQ11.

Agents print limit messages that include a reset time. The patterns
(`ah_account_limits::text`, AL19b), each a declared variant of its agent's
surface:

| Agent       | Surface                                       | Pattern                  | Versions              | What the agent prints (source)                                                                                                                                                                                                                                                                                                                                                                                                                  | Window                                                                            |
| ----------- | --------------------------------------------- | ------------------------ | --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| Claude Code | `anthropic.claude_code_limit_message`         | `hit_your_limit_v1`      | all known             | `You've hit your <name> · resets <time>[ · …]`, the name from the rate-limit type (`session limit`, `weekly limit`, `Opus limit`, `Sonnet limit`; the overage, credit and spend states have their own names), the time `3pm (America/New_York)` today or `Oct 27, 3pm (UTC)` another day, with the year after the day in another year (**C** from the 2.1.300 bundle: its `at` and `dA(resetsAt, true)`; **U** on the wire until the live step) | `rolling_5h` or `weekly` (scope `opus`, `sonnet`); the other names record nothing |
| Codex       | `openai_chatgpt.codex_limit_message`          | `usage_limit_at_v2`      | 0.53.0 and later      | "You’ve hit your usage limit. … Try again at 3:05 PM." (or "… or try again at …"), "Try again at Mar 4th, 2026 3:05 PM." when the reset falls on another day, in local time; "Try again later." without a reset (**C**, `retry_suffix` and `format_retry_timestamp` in `third-party/codex/codex-rs/protocol/src/error.rs`; rust-v0.53.0 first carries commit dcf73970d2)                                                                        | `other`, account-wide (the message names no window)                               |
| Codex       | `openai_chatgpt.codex_limit_message`          | `usage_limit_in_v1`      | before 0.53.0         | "You've hit your usage limit. Try again in 3 hours 32 minutes." (**C**, the removed `format_reset_duration`)                                                                                                                                                                                                                                                                                                                                    | `other`, a relative reset                                                         |
| Codex       | `openai_chatgpt.codex_limit_message`          | `model_usage_limit_v1`   | all known             | "You’ve hit your usage limit for <model>. Switch to another model now, …" (**C**)                                                                                                                                                                                                                                                                                                                                                               | none: a per-model limit named by free text                                        |
| Gemini CLI  | `google_code_assist.gemini_cli_limit_message` | `usage_limit_reached_v1` | all known (76e4d7c04) | the lines "Usage limit reached for <model>." (`all Pro models` for a Pro model) and "Access resets at 3:05 PM UTC." (`Intl` `en-US` with a short zone name) (**C**, `useQuotaAndFallback.ts`)                                                                                                                                                                                                                                                   | `other`, scope `pro`, `flash` or `flash_lite` (the AL19 screen's tiers)           |

A message holds a limit message only when one of its lines **starts** with
the agent's anchor (`You've hit your`, `You’ve hit your usage limit`,
`Usage limit reached for`), after the frame and status markers a terminal
draws (`│`, `■`, `●`, `⎿`) and an `ERROR:` prefix. Markdown's quote and list
markers are kept, so a quoted or listed copy is not a match. Anything else is
ordinary output and records nothing.

An anchored line is read through the patterns of the agent's version
(exactly one must match; a version the session records as a placeholder,
such as `latest`, admits every pattern, whose recognizing rules are disjoint):

- a reading becomes an observation with `status = limited`, the reset and
  nothing more (no used share, no account name, no part of the message),
  `source = agent_output` and a fixed `source_detail` (`claude-code limit
message`, `codex limit message`, `gemini-cli limit message`);
- a known message that states no window records nothing: no reset, a reset
  in a zone the clock cannot place, a spend, credit or per-model limit;
- an anchored line that no pattern of the version recognises, or whose
  recognised pattern does not parse, is **Drift**. It records nothing and is
  reported only through the opt-in breakage path ([Breakage
  telemetry](#breakage-telemetry)), as identifiers only.

It never records a guessed value. Times are read in the agent's local zone,
which a daemon-launched agent inherits from the daemon: the offset at the
line's time, and the zone's name (`TZ`, else the system zone) to check a
named zone against. A named zone is placed only when it is a tz database
zone (an IANA name such as Claude Code prints, at the offset the zone has on
the reset's day: a reset after a daylight-saving change is not an hour
off; a wall-clock time the change repeats is its later instant, one it
skips an hour on, so the reset is never early), a UTC spelling, the
daemon's own zone, an explicit `GMT±h[:mm]`, or one of the fixed North
American abbreviations `Intl` prints for `en-US` (`PDT`, `EST`, …). A
local time without a zone (Codex) is placed the same way in the daemon's
zone when its name is a tz database one, else at the offset at the line's
time. A time without a date is its next occurrence after the line. An agent
launched with its own `TZ` (an agent environment override) prints Codex's
zone-less times in that zone, which the daemon does not know: those read
off by the difference.

**Forged lines.** The anchor rule cannot tell the agent's limit message from
the same words the agent prints at line start itself (its prose, or a tool's
output it repeats), so a session's output can forge a reading. What a
forgery can do is bounded (AL19b review): it is recorded only for the
account the session itself is bound to, its status is always `limited` (it
can make that account look exhausted), it never moves earlier the reset of a
window already recorded as limited (a message whose reset is earlier than
that of the latest row, from any source, still limited at the line's time
records nothing, so an account is never shown available early; a limited
row without a reset takes the message's), and its reset must lie no
earlier than the line (less a minute) and no later than the longest window
the message names plus an hour (`rolling_5h`: 5 h; `weekly`: 7 days;
Codex, whose message names no window: 7 days; Gemini CLI's time of day: a
day). A reset outside that range is drift (`out_of_range`) and records
nothing. A later reading of the next window instance from any other source
outranks a forged one (merge rule).

**The subscriber.** `AgentLimitMessageObserver`
(`ah_rest_server::account_limits::agent_output`) is a `SessionEventObserver`
on the daemon's session store: the store calls it for every event it has
stored and is publishing (`SessionEventObservers::notify`, after the durable
write and the `events.ahr` append of `ahr_events.rs`).
`DefaultServerDependencies` registers it beside the cache-warmth tracker
when the server has an `account_limits_device_id` (a device daemon) and is
not the hosted plane. It reads only the agent's own output: a `log` event
without a tool execution id (an agent message or the agent process's
output) and an `error` event, never tool output, thoughts or tool calls. A
cheap anchor test runs on the publishing task; a candidate (at most 16 KiB)
goes to one worker task, in publication order, through a queue of at most
256 that the publishing task never waits on (a candidate beyond it is
dropped and counted; the worker reads and writes the database).

**Which account.** The observation is for the account the session's ledger
shows **at the line's time**: the last entry of the session row's account
lineage bound at or before it (the row's `associated_account` when it has
no lineage), qualified with the session's agent. An account the proxy
failed over to after the line is never blamed for it. A session the daemon
holds no row for (a direct `ah <agent>` launch registers only its
recording), or one bound to no account, records nothing. A repeated message
of the same window and reset within 10 minutes is recorded once.

**Privacy.** No part of a message is stored, logged or reported: the
window's scope and label are the pattern's fixed spellings, log lines name
the surface, the pattern and the outcome, and a drift event names the
surface, the pattern, the field class and the pattern's own path segment.

#### Rank 3, active: the agents' own usage screens

Serves: AL-AREQ1, AL-AREQ3, AL-AREQ7, AL-AREQ9, AL-AREQ11.

Each subscription agent has a screen that shows the account's limits:
Claude Code's `/usage`, Codex's `/status` and Gemini CLI's `/stats`. The
**agent-screen collector** starts the agent headless, on the account's
stored credential, opens that screen, reads it, and exits. It records
`source = agent_output`, with `source_detail` naming the screen (for
example `claude-code /usage`).

Why it is worth having beside the provider API collectors: the agent's
vendor updates its client together with its usage endpoint, so the screen
keeps working through an endpoint change that breaks Agent Harbor's body
parser, and it needs no browser profile. It drifts only when the vendor
changes how the screen is rendered, which variant recognition detects
(see [Variant recognition](#variant-recognition)).

**Drivers.** Each agent has a driver with up to two routes. The first one
the agent's version supports is used:

| Agent       | Structured route (preferred)                                                                                                                                                                                                                                                                                                                                                                                | Screen route                                                                                                                                                                                                                                               |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | `claude -p /usage`. The 2.1.300 bundle defines a second `usage` command of type `local` with `supportsNonInteractive`, enabled when the session is not interactive (**C** that it exists, and that a `local` command answers without a model turn; **C** from the bundle what it prints: a preamble and `Current session: N% used · resets Oct 25, 3pm (UTC)` lines; **U** on the wire until the live step) | `/usage` in the interactive TUI (**C** command; **C** from the bundle the wide layout: title, bar with `N% used`, `Resets …`; **U** on the wire)                                                                                                           |
| Codex       | `codex app-server`, JSON-RPC `account/rateLimits/read`, which answers `rateLimits` and `rateLimitsByLimitId` (**C**, `third-party/codex/codex-rs/app-server-protocol/src/protocol/v2/account.rs` `GetAccountRateLimitsResponse`). Agent Harbor already drives the app server (`crates/ah-agents/src/agent_fork/codex_app_server.rs`)                                                                        | `/status`: a "Limits" block with one row per window, labelled from the window length (`5h`, `weekly`, …) with "(resets …)" (**C**, `tui/src/status/card.rs`, `status/rate_limits.rs`, `chatwidget/rate_limits.rs` `limit_label_for_window`)                |
| Gemini CLI  | none known                                                                                                                                                                                                                                                                                                                                                                                                  | `/model` (AL19: in `third-party/gemini-cli` at 76e4d7c04, `/stats` refreshes the quota but prints "Use /model to view model quota information"; `/model` refreshes it too and draws "Model usage" rows, **C**, `ModelQuotaDisplay.tsx`; **U** on the wire) |

A structured route is still agent output: the agent makes the usage call
and Agent Harbor reads the agent's answer, not the provider's.

**The run.**

- **Credential.** The agent is launched through the same projection as
  `ah <agent> --credential-account <name>` (AL2b): the account's stored
  credential is projected into an Agent Harbor-owned throwaway home, in an
  empty, Agent Harbor-owned working directory. Nothing of the operator's
  own agent home is read or written. A credential the agent rotates during
  the run is written back by the projection's existing write-back, as for
  any launch.
- **Never refreshes.** Like a rank-2 collector, the run does not start
  when the access credential has expired or expires within 10 minutes; it
  returns `CredentialExpiredAwaitingAgentRefresh`. So the agent has no
  reason to refresh a rotating token during a collection, and the
  write-back above is a safeguard, not a path the collector relies on.
- **No model quota.** The agent runs behind the transparent capture proxy
  in **collection mode** (`raw-tls-mitm-launch --collection-mode`): the
  proxy forwards only the requests on that agent's allow-list of
  non-inference endpoints (its usage endpoint, and the account, profile,
  feature-flag and quota calls its startup needs), and answers every other
  request locally with an error, without contacting the provider. The
  allow-list is per agent and is a constant beside the driver, cited to the
  client source. It is default-deny on purpose: a deny-list of inference
  paths would miss an inference endpoint the vendor adds. A refused
  request is counted by host and path template in the collector state
  (`refused_requests`), never with a body, so a maintainer can extend the
  allow-list when an agent version needs a new startup call.
- **Never logs in, never prompts.** The driver types only the screen's
  command and the keys that close it. A login screen, an OAuth or
  device-code prompt, or a "credential expired" screen yields `SignedOut`
  (or `Invalid`) with no further input. First-run dialogs (folder trust,
  theme, onboarding) are recognised as known screens and answered only
  where the driver has an explicit rule for that screen and version; any
  other screen is an unknown variant and yields `Drift`.
- **Headless and bounded.** The agent runs in a pseudo-terminal of a fixed
  size (120×40) with a terminal emulator in the daemon (`vt100`, as
  `crates/ah-recorder` and `crates/tui-testing` already use), never on the
  operator's display. The whole run is bounded at 60 s, after which its
  process group is killed and the outcome is `Transport { code: timeout }`.
- **Not recorded.** The run is not an agent session: it writes no `.ahr`
  recording, no session row and no chat history, and the screen buffer
  never leaves the parser. The screen can show the account's email or
  organization name; only the parsed window fields are kept.
- **Paced.** At most one agent-screen collection runs per device at a time,
  and each account waits at least 15 minutes between them, as for the
  browser collector.
- **Opt-in.** The collector runs only when
  `credentials.account-limits.agent-screen-enabled` is true and
  `agent_screen` is in `collectors` (see [Refresh scheduler](#refresh-scheduler)),
  because it starts agent processes on the device and needs the agent's
  binary installed. A manual refresh is bound by the same keys.

The agent's usage call passes through the capture proxy, so when the
proxy's body parser can read it, the same run also records a `proxy_body`
observation (AL8). The two are separate observations of one call; the
merge rule ranks `proxy_body` above `agent_output`.

**What counts as no quota, and how it is verified.** None of the three
screens sends a prompt: each reads the agent's usage endpoint, which is not
an inference call (see [Provider sources](#provider-sources)). That alone
is not trusted, because an agent makes other calls at startup, and a
version may add a model call there (to check a credential, warm a cache or
name a session) without notice. Collection mode makes the guarantee
structural: an inference
request cannot leave the device. The tests check it three ways:

1. Hermetically, against the fixture provider, which counts calls per
   endpoint: every agent-screen test asserts that the inference endpoints
   counted zero calls, and that the usage endpoint counted one.
2. A falsifying run of the same test with collection mode off and a test
   agent that sends one prompt at startup turns the zero-count assertion
   red, which shows that the guard, not luck, holds the count at zero.
3. Live (AL19's NEEDS-LIVE step): the operator reads an account's windows
   through the provider API collector, runs several agent-screen
   collections, reads them again, and finds no window moved beyond its
   ordinary drift; `refused_requests` lists any inference request an agent
   attempted.

**As built (AL19).** `ah_account_limits::screens` holds the pure parsers
(one declared variant per known layout, sign-in screens included, read
through `ah_account_limits::variants`) and the allow-lists; the collector is
`AgentScreenCollector` in `ah-cli`'s daemon (`agent_screen`, rank 3, Unix
only). What differs from, or settles, the design above:

- _Routes._ Claude Code: `claude -p /usage`, then the TUI's `/usage` only
  when the first route prints nothing. Codex: the app server's
  `account/rateLimits/read` (with `excludeResetCreditDetails`), then `/status`
  only when the app server does not know the method; the `/status` variant
  knows the `codex` bucket only and refuses a card with other buckets.
  Gemini CLI: `/model`. Only `initialize`, `initialized` and the read are
  sent to the app server, and a TUI receives only the command, Enter and
  Esc (which closes the usage screen); never a prompt.
- _No refresh token._ The credential is projected without its refresh
  token (Codex's is emptied, as its `auth.json` requires the member), so a
  rotation cannot happen and there is nothing to write back; the agents'
  token endpoints are also off every allow-list.
- _Collection mode_ also refuses a `CONNECT` to a host without a route
  (outside collection mode it is tunnelled), and the agent is given the
  listener as its `HTTPS_PROXY`, so a host the redirector does not know
  reaches the listener and is refused rather than dialled.
- _Egress confinement._ The proxy variables and the redirector reach an
  agent that honours them; neither binds one that does not (a client
  library that ignores `HTTPS_PROXY`, a provider address the redirector was
  not given, a static binary the preload never loads into). So in
  collection mode the launcher confines the agent, and every process it
  starts, with a Landlock ruleset (ABI 4, `LANDLOCK_ACCESS_NET_CONNECT_TCP`)
  that allows a TCP connect to the listener's port only; any other connect
  fails with `EACCES` and the listener is the agent's only TCP egress. A
  host that cannot enforce it (macOS, a Linux kernel before 6.7) refuses
  collection mode, and the collector then supports no account there:
  agent-screen collection is Linux-only until macOS has an equivalent
  confinement (a Seatbelt profile that allows outbound connections to the
  listener only). Landlock governs TCP only; UDP is not confined, which
  matters only for an agent that speaks HTTP/3, and none of the three does.
- _Cleanup._ The run's process group is killed on every way out of a run,
  the collector's own future being dropped included, so no process the
  agent started outlives it; the throwaway home is removed with it, and one
  a killed daemon left behind is removed by a later run once it is older
  than 10 minutes.
- _Pacing under concurrency._ The 15-minute spacing is judged again after
  the run takes the device's run lock, so concurrent refreshes of one
  account (a burst of manual refreshes, or one racing a tick) run the agent
  once and the others are refused with `backoff`.
- _Drift or hang._ A screen no variant knows is drift once the agent has
  drawn something after the command and stopped changing it; an agent that
  draws nothing after the command is hung and ends at the bound.
- _Time._ Every agent runs with `TZ=UTC`; Claude Code's printed zone must
  match the clock the parser is given, or the reading is refused.
- The plan an agent reports (Codex's `planType`) is not recorded as a fact
  yet.

**Claude setup-token accounts.** This collector was proposed as the
natural route for Claude accounts that hold only a `claude setup-token`
credential, which cannot read `/api/oauth/usage` (see
[Open Questions](#open-questions), item 2). The client source does not
support that yet. Claude Code's `/usage` reads its utilization through the
same `fetchUtilization` that returns without a request unless the
credential's scopes include `user:profile`, and a setup token has
`user:inference` only. So under a setup token, `/usage` most likely shows
no plan usage, or only what the process learned from the limit headers of
its own earlier responses, and a collection run makes none. AL19's live
step settles what `/usage` prints under a setup token. Until then the
driver's `supports` is false for setup-token-only Claude accounts, and the
choice of a route for them is [Open Question 7](#open-questions). As built
(AL19), the collector does not support such an account, starts nothing for
it, and `ah credentials status --refresh` says why.

#### Rank 4: browser pages

This is the fallback for accounts whose only usable credential is a browser
session, and for providers with no usable API. It runs
`ah browser run-script --profile <browser_profile> --service <svc> --json`
through the existing Electron automation host (`execute_browser_script`,
`crates/ah-cli/src/browser.rs`), with an extended `browser_usage_runtime.js`.
The rules:

- **Prefer data over DOM.** Inside the page, the collector first fetches the
  JSON the web app itself loads, sent from the page with the page's own
  cookies. For claude.ai this is `GET /api/organizations/{org_uuid}/usage`
  (`{org_uuid}` from `GET /api/organizations`), **confirmed live 2026-10-27**
  across every authenticated local profile (all HTTP 200; the normalized read
  is `limits[]`, each entry `{kind, group, percent, severity, resets_at,
is_active, scope}`, `percent` on a 0-100 scale). For chatgpt.com it is
  `/backend-api/wham/usage`, still **unconfirmed** (see the provider table).
  DOM scraping is the last resort, used only when the in-page fetch is
  unavailable.
- **Never log in.** If the page redirects to a login page, or a login form
  is present (the existing per-provider login-check selectors, for example
  `adapters/gemini/login-check.ts`), the collector returns `SignedOut`
  without interacting with the form.
- **Paced.** At most one browser collection runs per device at a time. Each
  account waits at least 15 minutes between browser collections. The
  collector uses the human-cadence idle pacing helper from AH-Browser M9.
- **Headless.** The run uses the existing headless compositor path
  ([Browser-Automation/README.md](Browser-Automation/README.md)). It never
  opens a window on the operator's display.
- **Locked profile.** If the profile is locked by another use
  (`browser_profile_lock.rs`), the collector reschedules rather than waits.
- **One throttle state per profile, shared with the chat-history
  backfill.** `ah chat-history backfill` drives the same browser profiles
  against claude.ai and chatgpt.com. It records each throttle stop in
  `chat_backfill_cursors.throttled_until`, keyed by `(provider,
profile_name)` in the daemon database
  (`BackfillSweepState` in `crates/ah-local-db/src/chat_history.rs`;
  `open_throttle_window` in `crates/ah-cli/src/chat_history_cmd.rs`). The
  profile lock only serializes runs; it does not stop one job from starting
  right after the other was throttled. So:
  - before a run, the browser collector reads `throttled_until` for its
    `(provider, profile)` and, while that window is open, reschedules to its
    end without loading a page;
  - when the provider throttles the collector (429, `Retry-After`, or the
    provider's rate-limit page), the collector extends `throttled_until`
    for the pair to the later of the stored value and its own window, so
    the next backfill sweep waits too;
  - the collector touches only `throttled_until`. It never changes the
    backfill's cursor columns, `last_outcome` or `deferred_count`.

  This needs a narrow, key-free accessor on the cursor row
  (`BrowserProfileThrottle` in `ah-local-db`), because the throttle columns
  are not encrypted and the collector does not hold the chat-history key.
  The chat-history store creates `chat_backfill_cursors` with idempotent
  statements when it first opens, not through a migration, so the table is
  missing on a daemon that has never run chat history. The accessor
  therefore runs the same key-free schema statements (one shared function),
  and reads no throttle where the table is missing.
  The provider names are the backfill's (`claude`, `chatgpt`, `grok`: the
  backfill also sweeps grok.com, so its pair is shared too); Cursor has no
  backfill and uses the same table under its own name.

As built (AL13):

- **Collector.** `browser_page` (rank 4,
  `ah_cli::daemon::browser_page_collector::BrowserPageCollector`), registered
  by the daemon beside the other collectors. It supports an account whose
  limit provider has a page (`anthropic` → `claude`, `openai-chatgpt` →
  `chatgpt`, `cursor`, `xai` → `grok`; Gemini has none) and whose registry
  entry names an Agent Harbor browser profile (`accounts.toml`
  `browser_profile`, carried as `AccountRef::browser_profile`). An account
  whose stored credential is missing or not presentable but that names a
  profile (a Cursor or Grok login kept in its profile) is handed to the
  collectors without headers, so only this collector serves it.
- **One run.** The shared throttle is read first (an unreadable window fails
  closed, `throttle_state`), then the profile lock (`profile_locked`: a
  transport outcome the scheduler backs off from, no page loaded), then the
  idle pacing helper's gap after the device's last browser collection (at
  least 20 s, waiting at most 45 s). The run creates a fresh headless
  instance of the profile
  (`ah browser instance new --profile <p> --name ah-limits-<id> --idle-timeout 180`),
  runs `ah browser run-script --instance … --service <svc>` with
  `return await ahBrowserUsage.capture()`, and kills the instance, whatever
  the outcome; the whole run is bounded at 120 s. Only the script's result
  is read from the envelope, never its messages or events. The run's `ah`
  processes always use the Electron host (`AH_BROWSER_SCRIPT_BACKEND` is
  pinned) and never inherit `AH_BROWSER_USAGE_BASE_URL` from the daemon, so
  the page is always the provider's own origin (only the tests set it, on
  the runner). The pacing records a collection's start after its own wait.
- **Agent Harbor's profiles only.** The profile is opened only when it is a
  real directory directly inside the Agent Harbor profile root (a valid
  profile name, not a symbolic link, canonically a child of the root);
  anything else is `Unsupported` and no browser starts. The user's own
  browser profiles, cookie stores and password stores are never read.
- **Signed out.** The stop lifts, as for any collector, when the account's
  credential files change, and also when the account's profile
  `metadata.json` changes (size or modification time): Agent Harbor rewrites
  it when it signs the profile in again, and the collector's runs never
  write it. The browser's own files are not examined, because every run
  changes them.
- **Not blocking the other collectors.** A tick keeps up to eight account
  turns running and starts the next as soon as one ends, so a browser
  collection (pacing and run, up to about 165 s) delays only its own
  account; the per-host lock still keeps browser collections one at a time.
- **The runtime's `capture()`.** It loads the service's usage page, answers
  `signed_out` for a login route or host, the providers' login controls
  (the Electron adapters' `loggedOut` selectors) or a password field, and
  `throttled` for a 429 navigation; it then runs the service's JSON plan in
  the page (claude.ai `api/organizations` → `api/organizations/{org}/usage`;
  chatgpt.com `api/auth/session` → `backend-api/wham/usage` with the
  session's access token, which never leaves the page; cursor.com
  `api/auth/me` → `api/usage?user=`; grok.com `POST rest/rate-limits`). A 401
  is `signed_out`, a 429 `throttled` with its `Retry-After`; a route that is
  not there (403/404/405/410 or not JSON) falls back to the DOM meters
  (`role="progressbar"`, `progress`, `data-testid="usage-meter"` as logical
  elements); Grok has no DOM fallback and answers `no_source` (no window, no
  error). The runtime types, clicks and submits nothing.
- **Parsing.** `ah_account_limits::browser_pages` reads the capture through
  `variants` (`claude_json_v1`, `claude_dom_meters_v1`, `chatgpt_json_v1`,
  `chatgpt_dom_meters_v1`, `cursor_json_v1`, `cursor_dom_meters_v1`,
  `grok_json_v1`): exactly one recogniser, the DOM fallback a variant of its
  own, every window or none. Windows carry `source = browser_page` and the
  route's path template as `source_detail`. A drift is logged with the
  surface, the variant and the field class. AL24 registered these surfaces
  (`anthropic.claude_ai_usage_page`, `openai_chatgpt.usage_page`,
  `cursor.dashboard_usage_page`, `xai.grok_rate_limits`) and stores the
  variant as `last_variant`. A lookup step of the JSON plan (claude.ai's
  organization list) that answers JSON without the member the plan takes
  from it answers `unknown_variant` (drift, no window), never the DOM
  fallback.
- ⚠ **The limits-only JSON (AL50, implemented; U).** The in-page usage JSON's
  normalized read is `limits[]` (seen live on 2026-10-27), so a capture
  whose JSON has neither `five_hour` nor `seven_day` is read through it by
  a page variant of its own, `claude_json_v2`, which delegates to the body
  variant `v2` ([Provider sources](#provider-sources), "The usage JSON with
  only `limits[]`"). An empty `limits[]` is a successful read with no
  window, never the DOM fallback and never drift. **U** until AL50's live
  capture of member names and kinds.
- **The 5-hour-limit signal (AL48).** A claude.ai capture also yields the
  account's 5-hour-limit marker, when it carries a verdict
  ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
  The JSON route reads signal (a). It is the usage API's layout, and
  `claude_json_v1` recognises a body with `seven_day` and no `five_hour`, as
  a verified account's may be. The DOM fallback reads signal (b): the
  "Current session" meter is there or it is not, among the weekly meters.
- **The shared throttle.** `ah_local_db::chat_history::BrowserProfileThrottle`
  (`throttled_until`, `extend`: a compare-and-set on `throttled_until`
  alone); `chat_backfill_cursors`' key-free schema is
  `ensure_backfill_cursor_schema`, called by the chat-history store and the
  accessor. A throttle without `Retry-After` records 15 minutes.

### Provider sources

Status marks the evidence: **C** means confirmed in the provider's own
client source or official documentation; **U** means unconfirmed (community
tools, inference, or names without a confirmed layout). Paths under
`third-party/` are the source clones in this workspace. Line numbers are
approximate anchors as of 2026-10-21; the symbol names are the durable
identifiers.

| Limit provider (agents)                                               | Rank 1: headers                                                                                                                                                                                                   | Rank 1/2: usage endpoint                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Rank 4: browser                                                                                                                                                                                                                                                                                                                     | Windows produced                                                                                                                                                                                              |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `anthropic` (Claude subscription)                                     | `anthropic-ratelimit-unified-*` (**C** names, the 0-1 utilization scale and Unix-second resets, from the Claude Code 2.1.300 bundle `RS()` and `limit_reset.rs`)                                                  | `GET https://api.anthropic.com/api/oauth/usage` with `anthropic-beta: oauth-2025-04-20` and the OAuth bearer (**C** path and header; **C** layout, from the Claude Code 2.1.300 bundle's response schema and `/usage` renderer: windows `five_hour`, `seven_day`, `seven_day_oauth_apps`, `seven_day_opus`, `seven_day_sonnet` as `{utilization, resets_at}`, `utilization` a **percentage** (rendered `Math.floor(utilization)% used`) and `resets_at` an ISO 8601 string or null; `limits[]` `{kind, group, percent, resets_at, severity, is_active, scope.model.display_name}`, whose `weekly_scoped` entries are per-model weekly windows; `extra_usage` `{is_enabled, monthly_limit, used_credits, utilization, currency}` in minor units of the currency. AL8's live step confirms the values). **C** (AL12, client source): Claude Code calls it only with a credential whose scopes include `user:profile`; a `setup-token` credential has `user:inference` only, so the collector never sends one (whether the server would accept it stays untested by design); nor a login whose stored scopes lack `user:profile`, and a `403` from the endpoint is `no_usage_scope`, never a verdict on the credential | claude.ai in-page usage JSON `GET /api/organizations/{org_uuid}/usage` (`{org_uuid}` from `GET /api/organizations`; **confirmed live 2026-10-27**, all profiles HTTP 200, `limits[]` the normalized read), then the DOM                                                                                                             | `rolling_5h`, `weekly`, `weekly/opus`, `weekly/sonnet`, other `seven_day_*` scopes, `credits` (extra usage)                                                                                                   |
| `anthropic-api` (API key)                                             | `anthropic-ratelimit-{requests,tokens,…}-*` (**C**, Anthropic docs; `health.rs` already parses them)                                                                                                              | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                | `per_minute/*`                                                                                                                                                                                                |
| `openai-chatgpt` (Codex, ChatGPT)                                     | `x-codex-*` (**C**, `codex-api/src/rate_limits.rs` `parse_rate_limit_for_limit`, about lines 57-96); the in-stream `codex.rate_limits` event (**C**, `responses_websocket.rs`, `protocol.rs` `RateLimitSnapshot`) | `GET https://chatgpt.com/backend-api/wham/usage` with the bearer and `ChatGPT-Account-Id` (**C**, `backend-client/src/client/rate_limit_resets.rs` about lines 124-129; payload `codex-backend-openapi-models/src/models/rate_limit_status_payload.rs`, `rate_limit_window_snapshot.rs`): `plan_type`, `rate_limit.{primary,secondary}_window.{used_percent, limit_window_seconds, reset_after_seconds, reset_at}`, `credits`, `additional_rate_limits[]`. **C** (AL12b, client source): the collector sends what Codex's backend client sends (`Client::headers` in `backend-client/src/client.rs`): `User-Agent: codex-cli` (its fixed fallback), the bearer and `ChatGPT-Account-Id`; it calls only a login whose credential names the account id (stored, or the id token's `chatgpt_account_id` claim); `plan_type` is the plan tier; a `403` is `no_usage_scope`                                                                                                                                                                                                                                                                                                                                              | chatgpt.com: the same endpoint fetched from the page with the session's access token (**U**)                                                                                                                                                                                                                                        | `rolling_5h`, `weekly`, per-limit scopes, `credits`                                                                                                                                                           |
| `google-code-assist` (Gemini CLI OAuth)                               | none known                                                                                                                                                                                                        | `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`, body `{project}`, Google OAuth (**C**, `gemini-cli/packages/core/src/code_assist/server.ts` `retrieveUserQuota`; `types.ts` `buckets[]{remainingAmount, remainingFraction, resetTime, tokenType, modelId}`); tier from `loadCodeAssist` `currentTier`/`paidTier` (**C**). **C** (AL12b, client source): the collector first calls `POST …/v1internal:loadCodeAssist` with the body of the Gemini CLI `setupUser` (`metadata` `{ideType, platform, pluginType: GEMINI}`, plus the configured `GOOGLE_CLOUD_PROJECT` when the stored login names one); the project is `cloudaicompanionProject`, else the configured one; the plan tier is `paidTier.id`, else `currentTier.id`. An account without a current tier has not been set up for Code Assist (the collector never sets one up) and one without a project is unsupported; a `403` is `no_usage_scope`                                                                                                                                                                                                                                                                               | gemini.google.com: none known (**U**). The former cookie `GET` of `/v1internal:retrieveUserQuota` there is not a served API and was removed (AL12b)                                                                                                                                                                                 | `other/<modelId>/<tokenType>` until the bucket period is confirmed                                                                                                                                            |
| `google-code-assist` (Antigravity)                                    | none known                                                                                                                                                                                                        | `v1internal:retrieveUserQuotaSummary` (**U**: appears only in the proxy's route allowlist, `mitm.rs` `is_known_llm_backend_support_endpoint`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | none                                                                                                                                                                                                                                                                                                                                | `other/*`                                                                                                                                                                                                     |
| `google-api` (Gemini API key)                                         | none known (**U**)                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                | none: the dashboard shows "no limit source"                                                                                                                                                                   |
| `github-copilot` (Copilot CLI; OpenCode's GitHub Copilot login, AL14) | none known                                                                                                                                                                                                        | `GET https://api.github.com/copilot_internal/user`, GitHub OAuth (**U**: community `copilot-api`, `CopilotUsageResponse` in <https://github.com/ericc-ch/copilot-api/blob/master/src/services/github/get-copilot-usage.ts>; no client source in `third-party/` calls it; only a mock in `scripts/probe_agent_credential_reload.py`): `copilot_plan`, `quota_reset_date`, `quota_snapshots.{chat,completions,premium_interactions}.{entitlement, remaining, percent_remaining, unlimited}`. Monthly reset on the 1st at 00:00 UTC (**C**, <https://docs.github.com/en/copilot/concepts/billing/copilot-requests>). AL14: `github_copilot.copilot_internal_user` sends the stored GitHub token as `Authorization: Bearer` (GitHub accepts it, **C**, <https://docs.github.com/en/rest/authentication/authenticating-to-the-rest-api>), `Accept: application/json` and an Agent Harbor `User-Agent` (required by the REST API, **C**); whether the endpoint also needs `copilot-api`'s VS Code editor headers is **U**. It never calls the `/copilot_internal/v2/token` exchange. Still **U** on the wire: AL14's live step confirms the shape                                                                         | github.com/settings/copilot (**U**)                                                                                                                                                                                                                                                                                                 | `monthly/premium_interactions`, `monthly/chat`, `monthly/completions`                                                                                                                                         |
| `cursor` (Cursor, Cursor CLI)                                         | none known                                                                                                                                                                                                        | `cursor.com/api/usage?user=…` with the `WorkosCursorSessionToken` cookie (**U**, community notes)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | cursor.com dashboard: the page's own JSON, then the DOM (**U**)                                                                                                                                                                                                                                                                     | `monthly` (billing cycle), per-model scopes when given                                                                                                                                                        |
| `xai` (Grok)                                                          | none documented; 429 / `RESOURCE_EXHAUSTED` only (**C** absence, xAI docs)                                                                                                                                        | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | grok.com: the web app's own rate-limits JSON call, `POST https://grok.com/rest/rate-limits` (**U**: named only by community browser extensions; reported fields `remainingQueries`, `totalQueries`, `windowSizeSeconds`; one extension reports that grok.com stopped returning remaining counts). AL13 confirms it in its live step | `other` with `window_seconds` (kind by window length) if the call is confirmed; otherwise "no limit source" and the signed-in state. Agent output and 429 faults can still record `limited` with a reset time |
| `openrouter` (OpenCode, Goose with an OpenRouter key)                 | none                                                                                                                                                                                                              | `GET https://openrouter.ai/api/v1/key` (**C**, OpenRouter docs, <https://openrouter.ai/docs/api-reference/limits>, re-checked 2026-10-21; aider reads `is_free_tier` in `third-party/aider/aider/onboarding.py`): `limit`, `limit_remaining`, `limit_reset`, `usage_daily/weekly/monthly`, `is_free_tier`, `free_model_daily_requests.{used, limit, remaining}` (the docs, re-checked 2026-10-24: the daily counters are per "current UTC day", the weekly one per "current UTC week, starting Monday", the monthly one per "current UTC month"; units are credits). AL14: `openrouter.key` sends the key as `Authorization: Bearer` (**C**, Cline's `useOpenRouterKeyInfo.ts`, which reads the older subset `{label, usage, is_free_tier, is_provisioning_key, rate_limit, limit}`) and `Accept: application/json`. The key's limit is the `credits` window (the balance is `limit_remaining`; a `null` limit is unlimited; a `limit_reset` period resets it at the next UTC boundary); the spend counters are `daily`/`weekly`/`monthly` with no limit. `is_free_tier` is not a plan and is not stored. Values **U** until the live step                                                                          | none                                                                                                                                                                                                                                                                                                                                | `credits`, `daily`/`weekly`/`monthly` usage, `daily/free_requests`                                                                                                                                            |
| `deepseek`                                                            | none                                                                                                                                                                                                              | `GET https://api.deepseek.com/user/balance` (**C**, DeepSeek docs: `balance_infos[]` per currency, `CNY` or `USD`, amounts as strings; `is_available`); AL20 `deepseek.balance`, an OpenCode `deepseek` key                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | none                                                                                                                                                                                                                                                                                                                                | `credits` per currency (`cny`, `usd`); `limited` when `is_available` is false or the balance is spent                                                                                                         |
| `moonshot` (Kimi)                                                     | none                                                                                                                                                                                                              | `GET https://api.moonshot.ai/v1/users/me/balance` (**C**, Kimi platform docs: `data.available_balance`, cash plus vouchers, in USD; inference refused at or below 0); AL20 `moonshot.balance`, an OpenCode `moonshotai` key (not `moonshotai-cn`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | none                                                                                                                                                                                                                                                                                                                                | `credits` in `usd`; `limited` at or below 0                                                                                                                                                                   |
| `zai` (GLM coding plan)                                               | none known                                                                                                                                                                                                        | `GET https://api.z.ai/api/monitor/usage/quota/limit` (**U** endpoint, body and `Authorization: Bearer`: the community CodexBar `zai.js`, `data.limits[]` of `{type, unit, number, usage, currentValue, remaining, percentage, nextResetTime}`, `unit` 1 day, 3 hour, 5 minute, 6 week; **C** that the plan uses 5-hour and weekly windows, docs.z.ai); AL20 `zai.quota_limit`, an OpenCode `zai-coding-plan` (or `zai`) key; a `nextResetTime` more than one window length (and a minute) ahead, or an answer with no `TOKENS_LIMIT`/`CREDIT_LIMIT` window, is drift and records nothing (AL20 review)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | none                                                                                                                                                                                                                                                                                                                                | `rolling_5h`, `weekly` (`TOKENS_LIMIT`/`CREDIT_LIMIT` by `unit` × `number`), `other/mcp` (`TIME_LIMIT`)                                                                                                       |
| `minimax` (Token Plan)                                                | none                                                                                                                                                                                                              | `GET https://www.minimax.io/v1/api/openplatform/coding_plan/remains` (**U** endpoint, body and `Authorization: Bearer`: the community scripts (cc-switch's extractor, the OpenClaw `minimax-usage` skills), `model_remains[]` of `{model_name, start_time, end_time, remains_time, current_interval_total_count, current_interval_usage_count}` and `base_resp.status_code`; **C** that the Token Plan meters model requests in five-hour and daily intervals, platform.minimax.io). The sources **disagree** on whether `current_interval_usage_count` is used or remaining, so the used share is not stored until the live step settles it (AL-AREQ9); none sends the `GroupId`. AL29 `minimax.remains`, an OpenCode `minimax` key (not `minimax-cn`, `www.minimaxi.com`)                                                                                                                                                                                                                                                                                                                                                                                                                                         | none                                                                                                                                                                                                                                                                                                                                | one window per metered model, scoped by model name: `rolling_5h` (five-hour interval), `daily`, else `other`; total and reset (`end_time`) in `requests`, used share and status `unknown`                     |
| `openai-api` (Codex or OpenCode with an API key)                      | `x-ratelimit-*` (**C**, OpenAI docs; `third-party/continue/core/llm/utils/retry.ts`)                                                                                                                              | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                | `per_minute/*`                                                                                                                                                                                                |
| `qwen` (Qwen OAuth)                                                   | none; only a 429 "free allocated quota exceeded" (**U**)                                                                                                                                                          | none                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                | `daily` from faults only                                                                                                                                                                                      |
| Amp; cloud agents (`CloudCodex`, `CloudCopilot`, `CloudCursor`)       | unknown                                                                                                                                                                                                           | unknown                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | unknown                                                                                                                                                                                                                                                                                                                             | not collected in this initiative; listed as "no limit source"                                                                                                                                                 |

⚠ **The usage JSON with only `limits[]` (AL50, implemented; operator decision
2026-11-04, U).** The Anthropic usage layout above is recognised as body
variant `v1` of `anthropic.oauth_usage` (page variant `claude_json_v1`) when
the body has `five_hour` or `seven_day`. Body variant `v2` is recognised by
an object with neither member and a `limits` array, for `/api/oauth/usage`
(the proxy's body recorder and the provider-API collector) and, through page
variant `claude_json_v2`, for the claude.ai in-page JSON:

- `kind` `session` is the account-wide `rolling_5h` window, `weekly` the
  account-wide `weekly` window, and `weekly_scoped` the window
  `weekly/<model display name>` (the existing rule for
  `scope.model.display_name`; an entry without one is skipped);
- `percent` is the used share on the 0-100 scale, and `resets_at` is an ISO
  8601 string or `null` (no reset). `group`, `severity`, `is_active` and
  other members are not read;
- an entry of an unknown `kind` is skipped, not drift;
- an empty `limits[]`, or one that yields no window after skipping, is "no
  subscription windows": a successful read that records no row and no
  marker, with the run `ok` and its outcome saying so. The account's
  earlier rows stay, as for any reading without a window;
- a known entry of the wrong shape is drift naming its field
  (`limits[].percent` missing, not a number or outside 0-100;
  `limits[].resets_at` neither a string nor `null`), and so is a second
  account-wide `session` or `weekly` entry: two values for one window would
  be a guessed reading (AL-AREQ9);
- the 5-hour verdict follows signal (a) as stated
  ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)):
  present with a `session` entry, else none.

The layout is **U** until AL50's NEEDS-LIVE capture (member names and kinds
only) confirms it.

_As implemented (AL50)._ Where the text above left a choice open:

- a `v2` window's `label` is its `kind` (`session`, `weekly`) or, for a
  scoped entry, `seven_day_<scope>` as in `v1`; a second `weekly_scoped`
  entry of a model already read is skipped, as in `v1` (only a second
  account-wide `session` or `weekly` entry is drift);
- the duplicate is drift of class `out_of_range` at `limits[].kind`; a
  `resets_at` that is a string but not RFC 3339 is `type_mismatch`
  (unparseable) at `limits[].resets_at`; an entry with no `kind` is skipped
  as an unknown one;
- `v2` reads no `extra_usage` (only `limits[]`); the optional members
  `cedar_ember` and `juniper_tide` are read beside it as for `v1`;
- the CLI's refresh line says "no subscription windows" for any successful
  refresh that recorded no window;
- the breakage registry (`ah_breakage_report::registry`, owned by the
  Breakage Ingestion API) lists `v2` and `claude_json_v2`, appended with
  AL50 (operator approval, 2026-11-04), so a drift of either is reported
  like any other.

None of the usage endpoints is an inference call, so polling them costs no
tokens. Whether the providers count usage-endpoint calls against any rate
limit is **unconfirmed**. The scheduler's pacing (below) bounds the call
rate regardless.

#### Coverage

Serves: AL-AREQ1, AL-AREQ3.

`ah_account_limits::coverage` (AL14) holds this table in code. Every agent
(`AgentSoftware`), with every stored-credential shape and kind, resolves
through `limit_provider_for` to a limit provider and from there to its
sources, built or planned, or to `no_limit_source`.
`test_every_agent_variant_has_a_limit_source_decision` fails when an agent
variant is added without an entry, and
`built_sources_match_the_code_that_implements_them` checks every built
source against the code that implements it (the collectors' `supports`, the
proxy's usage endpoints, the browser services, the agent-screen surfaces,
the agents' limit-message surfaces and the header families), so the table
can neither claim nor omit a source. As built after AL19, AL13 and AL14
(2026-10-24), with AL19b's `agent_output` column and AL20's collectors
(2026-10-26); no source is planned:

| Limit provider (agents, credential)                                | `proxy_header`                | `proxy_body`                                                                                                                                        | `provider_api`                                                       | `agent_output` (daemon sessions)              | `agent_screen` (Linux only)           | `browser_page` (profile + opt-in)         |
| ------------------------------------------------------------------ | ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | --------------------------------------------- | ------------------------------------- | ----------------------------------------- |
| `anthropic` (Claude Code `/login`)                                 | `anthropic-ratelimit-unified` | `anthropic.oauth_usage`                                                                                                                             | `anthropic.oauth_usage` (rotating login with `user:profile`)         | `anthropic.claude_code_limit_message` U       | `anthropic.claude_code_usage`         | `anthropic.claude_ai_usage_page` U        |
| `anthropic` (Claude setup token)                                   | `anthropic-ratelimit-unified` | none (Claude Code never calls it)                                                                                                                   | none (AL12)                                                          | `anthropic.claude_code_limit_message` U       | none (Open Question 7)                | `anthropic.claude_ai_usage_page` U        |
| `anthropic-api` (Claude or OpenCode key)                           | `anthropic-ratelimit`         | none                                                                                                                                                | none                                                                 | none                                          | none                                  | none                                      |
| `openai-chatgpt` (Codex login)                                     | `x-codex`                     | `openai_chatgpt.wham_usage`                                                                                                                         | `openai_chatgpt.wham_usage` (with the account id)                    | `openai_chatgpt.codex_limit_message`          | `openai_chatgpt.codex_status`         | `openai_chatgpt.usage_page` U             |
| `openai-api` (Codex or OpenCode key)                               | `x-ratelimit`                 | none                                                                                                                                                | none                                                                 | none                                          | none                                  | none                                      |
| `google-code-assist` (Gemini CLI login)                            | none                          | `google_code_assist.retrieve_user_quota`                                                                                                            | `google_code_assist.retrieve_user_quota` (onboarded, with a project) | `google_code_assist.gemini_cli_limit_message` | `google_code_assist.gemini_cli_stats` | none                                      |
| `google-code-assist` (Antigravity)                                 | none                          | none                                                                                                                                                | none (`retrieveUserQuotaSummary` U, no milestone)                    | none                                          | none                                  | none                                      |
| `google-api` (Gemini or OpenCode key)                              | none                          | none                                                                                                                                                | none                                                                 | none                                          | none                                  | none: `no_limit_source`                   |
| `github-copilot` (OpenCode's Copilot login, a Copilot CLI account) | none                          | OpenCode: none (unattributable, below); Copilot CLI: `github_copilot.copilot_internal_user` (its own call, which the remote-mode placeholder skips) | `github_copilot.copilot_internal_user` U (AL14)                      | none                                          | none                                  | none                                      |
| `cursor` (Cursor, Cursor CLI)                                      | none                          | none                                                                                                                                                | none                                                                 | none                                          | none                                  | `cursor.dashboard_usage_page` U           |
| `xai` (Grok)                                                       | none                          | none                                                                                                                                                | none                                                                 | none                                          | none                                  | `xai.grok_rate_limits` U (AL13 candidate) |
| `openrouter` (OpenCode key)                                        | none                          | none (unattributable, below)                                                                                                                        | `openrouter.key` (AL14)                                              | none                                          | none                                  | none                                      |
| `deepseek` (OpenCode key)                                          | none                          | none (unattributable, below)                                                                                                                        | `deepseek.balance` (AL20)                                            | none                                          | none                                  | none                                      |
| `moonshot` (OpenCode key)                                          | none                          | none (unattributable, below)                                                                                                                        | `moonshot.balance` (AL20)                                            | none                                          | none                                  | none                                      |
| `zai` (OpenCode Coding Plan key)                                   | none                          | none (unattributable, below)                                                                                                                        | `zai.quota_limit` U (AL20)                                           | none                                          | none                                  | none                                      |
| `minimax` (OpenCode Token Plan key)                                | none                          | none (unattributable, below)                                                                                                                        | `minimax.remains` U (AL29)                                           | none                                          | none                                  | none                                      |
| `unknown` (Amp, ACP, the cloud agents, an unrecognized shape)      | none                          | none                                                                                                                                                | none                                                                 | none                                          | none                                  | none: `no_limit_source`                   |

U marks a surface whose wire shape is unconfirmed (the provider table's
marks). Every source has conditions beyond its row: `proxy_header` needs the
account's traffic through the proxy; `proxy_body` needs the agent to make
the call itself through it, and the proxy to attribute the body: its passive
recorder knows the session's agent but not the stored credential's shape,
so it records a body only when `limit_provider_for(agent, None)` is the
endpoint's provider. An OpenCode session's body resolves to `unknown` and is
dropped, so OpenCode's Copilot login and OpenRouter key have no
`proxy_body` source (the matcher still recognises both endpoints, for the
Copilot CLI's traffic); `agent_output` needs the agent to run in a session
of the device daemon whose ledger binds the account (a direct launch that
registers only its recording records nothing), and records only when the
agent is refused for a limit; `agent_screen` needs
`agent-screen-enabled`, the agent's binary and a host that can confine the
agent's egress, which is **Linux 6.7 or later only** (Landlock): on macOS it
needs a Seatbelt profile (milestone AL19c, not built), so a macOS daemon has
no agent-screen source; `browser_page` needs `browser-enabled` and an Agent
Harbor browser profile the registry names for the account.

The **setup-token gap**: a Claude account that holds only a setup token has
no quota-free scheduled source unless it has a browser profile. Its windows
come from the proxy's headers when it is used, and from the claude.ai page
when the registry names a signed-in Agent Harbor profile for it. AL25 adds a
sixth source for that row only, `quota_probe`: `anthropic.unified_probe`
(requirement `probe_allowed`: not opted out, and for an unattended probe
`probe.enabled`), which spends quota and is bounded as
[Staleness-triggered refresh](#staleness-triggered-refresh-and-the-setup-token-probe)
says (Open Question 7, Option B). An account with a Claude Code `/login`
(OAuth) credential needs none of this: its usage API is free, so it is
refreshed as soon as it reads stale. That is a reason to prefer an OAuth
login over a setup token for an account the operator checks often.

**Registry accounts only.** Every collector and the dashboard list the
registry's accounts, and the registry holds only agents whose credentials it
stores (`AgentSoftware::supports_credentials`: Claude, Codex, Gemini,
Cursor, Grok, agy, OpenCode, Amp, and since G9 of the remote LLM proxy Goose, Qwen
Code and Copilot CLI,
[Remote-LLM-Proxy-Goose-Qwen-Copilot.md](Remote-LLM-Proxy-Goose-Qwen-Copilot.md)).
Copilot's collector also serves a Copilot CLI account's GitHub token, and
Copilot's and OpenRouter's collectors serve **OpenCode** accounts: OpenCode's GitHub Copilot login (`auth.json`
`github-copilot`, a non-expiring `gho_` GitHub token that OpenCode sends to
Copilot without a token exchange) and an OpenCode OpenRouter key
(`openrouter: {type: "api", key}`). `account_ref_for` reads the latter for
the collector only; `provider_headers` does not present it, so the proxy is
unchanged (as with a Gemini CLI login's bearer, AL12b). The DeepSeek, Kimi and Z.ai
collectors (AL20) serve OpenCode accounts the same way: an `auth.json`
provider key `deepseek`, `moonshotai` or `zai-coding-plan` (then `zai`), read
for the collectors only; the China platforms' entries (`moonshotai-cn`,
`zhipuai*`) are separate accounts on other origins and are not read, and an
OpenCode account is read through the first of its OpenRouter, DeepSeek, Kimi
and Z.ai keys only.

### Coding-plan usage sources, for an operator-side sweeper

The three coding-plan providers have **no browser page**. Their only usage
source is the key-based endpoint below — which is also the call the vendor's
own web app makes, which is how the community scripts found the Z.ai and
MiniMax ones, so reading it with the key needs no browser session.
`BrowserService` therefore has no variant for any of them and the coverage
table lists no `browser_page` source for them; the test
`the_coding_plan_providers_usage_endpoints_are_pinned_for_the_sweeper`
(`ah_account_limits::coverage`) fails if one is added without the other.

| Limit provider                         | Service name | Usage endpoint                                                                                            | Browser usage endpoint |
| -------------------------------------- | ------------ | --------------------------------------------------------------------------------------------------------- | ---------------------- |
| `moonshot` (the Kimi API Platform)     | `moonshot`   | `GET https://api.moonshot.ai/v1/users/me/balance`                                                         | none                   |
| `zai` (GLM Coding Plan)                | `zai`        | `GET https://api.z.ai/api/monitor/usage/quota/limit`                                                      | none                   |
| `minimax` (Token Plan)                 | `minimax`    | `GET https://www.minimax.io/v1/api/openplatform/coding_plan/remains`                                      | none                   |
| `kimi-code` (the Kimi Code membership) | `kimi-code`  | none published; `POST https://api.kimi.ai/coding/v1/messages`, whose answer's rate-limit headers are read | none                   |

The **Kimi Code membership** has no usage endpoint of its own: Moonshot
publishes none (Account-Onboarding.md §"Moonshot's two Kimi products"). Its
one source is the `kimi_code.key_check` collector (milestone AL32), a **quota
probe** like the setup-token probe: one minimal Messages request to
`api.kimi.ai/coding`, whose own `anthropic-ratelimit-*` (or `x-ratelimit-*`)
headers, if the gateway sends any, are the windows. Whether it sends such a
family is unconfirmed; an answer without one records no window and is not a
failure. Being a quota probe it runs only within
`[credentials.account-limits.probe]`'s bounds, so a sweeper that wants a
reading on demand should ask for a refresh rather than assume a recent one.
Its console page (`www.kimi.com/code/console`) does show the plan's usage, but
no endpoint for it is recorded anywhere here and none is guessed.

The membership's member, `kimi-code`, is read as its own credential family and
limit provider, never as the Kimi _API Platform_'s: `moonshot.balance` is the
platform's endpoint and refuses a membership key with 401, which would be
recorded as a signed-out account about an account that is healthy.
`MoonshotBalanceCollector` serves `moonshot` alone and the key check serves
`kimi-code` alone, so neither can be handed the other's key. The coverage table
decides an unregistrable agent as `no_limit_source` (`NotARegistryAccount`).

An OpenCode account's row names its limit provider only once a window is
stored: before that the registry says nothing about which provider an
OpenCode credential serves (`registry_shape` reads registry metadata, not
the credential), so the row reads `unknown` and `--provider openrouter`
does not list it. Select it by agent or by name for its first refresh
(`ah credentials status --refresh --agent opencode`); Open Question 12.

Two registry rows have no source although their limit provider's
`has_limit_source()` is true, so the REST list serves `no_limit_source =
false` for them: Antigravity (`agy`), and a Copilot or OpenRouter account
whose stored credential presents no bearer. The coverage table records them
as having no source (`NoSourceForThisAccount`); Open Question 12 asks
whether `no_limit_source` should follow the coverage table.

### Refresh scheduler

Serves: AL-AREQ3, AL-AREQ7.

`AccountLimitsScheduler` lives in `crates/ah-rest-server/src/account_limits/scheduler.rs`.
It runs **only in a device daemon** (a workstation or an executor), never
in a server. A server has no browser profiles and usually no account
credentials of its own, and a scheduler there would poll the same accounts
a second time. So it is not spawned beside `RateLimitWakeWorker` in
`server.rs`, which every `ah-rest-server` instance runs. The daemon runtime
(`crates/ah-cli/src/daemon/runtime.rs`) spawns it, next to the background
credential-sync driver, and stops it on daemon exit in the same way. `ah
server start` (`AccessPointArgs::run`, `crates/ah-cli/src/server/mod.rs`)
never spawns it. Neither do the server roles that reuse the daemon's
`--no-access-point-loop` mode, the fleet hub and `ah server
executor-gateway`: a durable fleet database, a durable or operator-managed
fleet identity, or `--no-rest` marks a server
(`AccessPointArgs::is_device_daemon`). Its interval driver follows `spawn_periodic_sync` in
`crates/ah-server/src/vault_sync.rs`. The daemon runtime injects the
collectors, including those that need the `ah` binary (the browser
collector).

The general task scheduler (`ah_scheduled_tasks_runtime::Runner`,
[Scheduled-Tasks.md](Scheduled-Tasks.md)) is not used. It launches agent
tasks, while this scheduler makes small per-account calls with
per-provider throttling.

**Opt-in configuration** (`[credentials.account-limits]`, documented in
[Configuration.md](Configuration.md) and
[configuration-keys-inventory.md](configuration-keys-inventory.md)):

```toml
[credentials.account-limits]
# Unattended refresh by this device's daemon. Off by default.
# The existing credentials.usage-refresh.enabled is read as an alias.
refresh-enabled = false
# Base interval; the adaptive rule below shortens or lengthens it.
base-interval = "30m"          # alias: credentials.usage-refresh.interval-seconds
min-interval = "2m"
max-interval = "4h"
# Collectors this device may run, cheapest first. Browser is opt-in on its own,
# because it needs authenticated browser profiles on this device.
collectors = ["provider_api", "agent_screen", "browser_page"]
browser-enabled = false
# The agent-screen collector (AL19) starts agent processes; opt-in on its own.
agent-screen-enabled = false
# Sync with a server from the [servers.<name>] catalog (see Multi-device).
# Read from the user configuration only, and a catalog name, never a URL (AL16).
# From AL40 it also names the hub every display surface reads (see Hub as the
# source of truth, which adds hub-timeout and fallback-max-age).
sync-server = ""               # empty = no sync
# Staleness-triggered refresh (AL25): a stale reading is refreshed through
# the account's quota-free path, whether or not refresh-enabled is on.
auto-refresh = true
auto-refresh-after = "15m"     # never sooner than this after the last reading

# The setup-token probe (AL25). Spends model quota; every key but
# exclude-accounts is security-critical. Unset keys follow
# fallback-exercise.device-class (production / development).
[credentials.account-limits.probe]
# enabled = false              # unattended probes; unset: false / true
# min-interval = "1h"          # per account, every probe; unset: 1h / 15m
# stale-after = "6h"           # unattended threshold; unset: 6h / 1h
# max-per-day = 4              # unattended, per device; unset: 4 / 48
exclude-accounts = []          # never probed, not even on --refresh
```

Passive collectors (rank 1 and rank 3) do not depend on `refresh-enabled`.
They record whenever traffic passes, because they cost nothing.

**Adaptive interval.** For each account, the next due time is computed
after every observation, from the merged latest windows (so observations
from other devices count):

1. Start at `base-interval`.
2. If any window has `used_percent >= 90` or `status = warning`, use
   `min(interval, 5m)`. At `>= 75`, use `min(interval, 10m)`. This follows
   the escalation Codex uses (60 s, then 30 s at 75 %, 15 s at 90 %, 5 s at
   99 %), scaled to a background job.
3. If any window resets within the next interval, schedule one collection
   for 30 s after the reset. That observation confirms the rollover and
   the fresh-window bonus.
4. If the account has had no session in 24 h and every window is below 50 %,
   use `max(interval, 2h)`.
5. If a fresh rank-1 observation of every window the collector would
   produce already exists, skip the call and recompute.
6. Clamp to `[min-interval, max-interval]`. Apply ±20 % uniform jitter so
   that accounts and devices do not synchronize.

**Throttling and backoff.**

- **Global cap.** At most one in-flight call per limit provider host per
  device, and at most 6 calls per minute per host. A collection that
  makes several requests to the host counts each one (the Code Assist
  collector's `loadCodeAssist` and `retrieveUserQuota` take two of the six;
  `calls_per_collection`, AL12b review).
- **Rate limits.** `Retry-After` (seconds or HTTP-date, RFC 9110 §10.2.3)
  or a 429 sets `backoff_until`. Without a header, the backoff is
  exponential: 5 min doubling, capped at 6 h. `consecutive_failures` is
  kept in `account_limit_collector_state`.
- **Signed out or invalid.** `SignedOut` or `Invalid` (a 401) records
  `signed_in = signed_out/invalid` in `account_credential_facts`. The
  scheduler then stops that collector for the account until the credential
  changes. It detects the change from the registry's modification time and
  the vault sync generation; it does not poll the provider to find out.
- **No usage scope.** A `403` from a usage endpoint (`NoUsageScope`: the
  credential may not read it, though it may still serve inference) is not
  a verdict on the credential. It records `last_outcome = unsupported` with
  `last_error_code = no_usage_scope` and looks again after `max-interval`;
  nothing is stopped and no signed-in state is written.
- **Drift.** `Drift` records `last_outcome = drift`, backs off 6 h, and
  surfaces as "collector needs update" on the dashboard. An operator who
  has opted in also reports it, payload-free, through the
  [Breakage Ingestion API](Breakage-Ingestion-API.md) (see
  [Breakage telemetry](#breakage-telemetry), AL22).

**Manual refresh** (AL11: REST, CLI, the WebUI button) enqueues the account at the
head of the queue. It is still subject to `backoff_until` and to the global
cap. A refresh blocked by backoff answers with that reason and the time it
ends; it does not call. Manual refresh works when `refresh-enabled` is off.
Enabling refresh means enabling the _unattended_ part only; a manual
refresh is an explicit operator action.

As built (AL11): the daemon runtime installs its scheduler into
`ah_rest_server::account_limits::manual::ManualRefresh`, which the REST
routes drive. A POST decides without any provider call whether the refresh
can run (`AccountLimitsScheduler::prepare_refresh`): `409` with the reason
when the collector is backing off or stopped, when this device has spent the
per-host cap of the current minute (`host_cap`, with the time a call frees
up, so a looping client is refused before anything runs), when no collector supports the
account (`no_collector`), or when its credential cannot be handed to one
(`credential_unavailable`, with a detail such as `credential_encrypted`).
Otherwise it answers `202 {refresh_id}` and makes the call on a background
task (`run_refresh`), cheapest collector first, under the per-host cap. A
manual refresh does not apply rule 5: the operator asked for the provider's
own reading, so fresh proxy observations do not suppress the call. An expired
access token ends as `awaiting_agent_refresh`; nothing renews it. A second
POST for an account whose refresh is still running answers that refresh's
id. A server has no scheduler, so its refresh routes answer `503`.

**An accepted refresh waits for the per-host cap (AL44).** The POST checks
each account alone against the cap of the current minute without taking a
slot, so "Refresh all" accepts every account of a host while one slot is
free, and the unattended turns take slots meanwhile. The background task
runs the accepted accounts one after another; when the cap defers one
(`host_cap` at run time), the task waits until the minute's oldest call
leaves it and runs that account again, up to two waits (each at most a
minute), and only then ends it `host_cap` with the time a slot frees up.
The cap itself still holds: no more than six calls reach a host in any
minute. Before AL44 an account deferred at run time ended `host_cap` at
once, so with more than six accounts on one host (every Claude account
shares `api.anthropic.com`) "Refresh all" left the rest stale, and the
outcome showed only inside each row's closed detail. A POST made while the
minute's cap is already spent still answers `409 host_cap` (one account) or
lists the account in `skipped` (all accounts), as before.

**Refresh all, per row (AL44).** Every account that "Refresh all" does not
refresh says so in its own row, not only in its detail: an account the
POST skipped (`no_collector`, `credential_unavailable`, `backoff`,
`host_cap`, a sign-out stop) and an account whose refresh ended without
reading anything show a short reason in the row's Data cell ("no refresh
path", "backing off until 14:32"), with the full sentence of its outcome
line on hover and to assistive technology; an account that is accepted but
still waits for its turn reads "queued". An account the refresh read shows
its new reading and age. The 120 s result timeout of a queued account runs
from the last progress of its refresh (any of its accounts starting or
finishing), and from its own `refresh_started` once it starts, so a long
"Refresh all" does not time out the accounts at its end.

#### Staleness-triggered refresh and the setup-token probe

Serves: AL-AREQ3, AL-AREQ7, AL-AREQ11 (and its one exception). Milestone
AL25 (AL-AUTO-REFRESH), the operator's request of 2026-10-25
(`issues/2026-10-25-stale-account-limits-are-only-annotated-never-refreshed-and-setup-token-accounts-have-no-active-path.org`).

Passive capture updates a window only when the account is used, so with no
traffic the dashboard goes stale. The "(stale)" classification
([Staleness and presumed resets](#staleness-and-presumed-resets)) therefore
**triggers** a refresh instead of only annotating the reading.

**The trigger, every tick, no flag.** On every tick (30 s), whether or not
`refresh-enabled` is on, the scheduler takes a **stale turn** for each
account after its ordinary turn (when there is one), when `auto-refresh` is
on (the default):

1. The account needs a refresh when it has no window yet, or when any of its
   windows classifies `stale` or `rolled over` and the newest of them was
   observed at least `auto-refresh-after` (15 minutes) ago. A `held` window
   never triggers (a reported limit holds until its reset), and a fresh
   account triggers nothing. Freshness is classified with the account's
   expected interval exactly as the surfaces classify it, so the trigger
   fires on what the operator sees as "(stale)".
2. It walks the account's **active paths** cheapest first (below). A path
   runs only when the collector's standing allows a call (not stopped by a
   sign-out, not backing off, its own pacing passed) and its last attempt
   for the account is at least `auto-refresh-after` old: a path that just
   failed or answered "unsupported" is not called again every tick. The
   per-host cap applies as for any call. A path that served the account ends
   the turn; one that could not serve it (an expired access token, a sign-out,
   unsupported) passes the turn to the next path, as a scheduled turn does.
3. The call runs in the background on the scheduler's task: the status call
   (`GET /account-limits`, `ah credentials status`) never waits for it. It
   returns the stored reading at once and marks the account as
   [refreshing](#in-flight-refreshes); the new windows reach the store, and
   SSE subscribers, when the call ends.

A stale turn does not apply rule 5 (a stale account has no fresh passive
reading to skip on), never runs a fallback exercise, and does not move the
adaptive due time of an ordinary turn beyond what a successful reading
moves it to. `auto-refresh = false` turns the stale turn off and restores
the AL10 behaviour (unattended refresh only with `refresh-enabled`).

**Active paths, per account type.**

| Account                                                             | Active path (cheapest first)                                                              | Cost                              | When stale                                              |
| ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | --------------------------------- | ------------------------------------------------------- |
| Claude Code `/login` (OAuth), Codex ChatGPT login, Gemini CLI login | the rank-2 usage API (`/api/oauth/usage`, `/backend-api/wham/usage`, `retrieveUserQuota`) | none: no inference                | refreshed freely, at most once per `auto-refresh-after` |
| Copilot, OpenRouter accounts with a usage collector (AL14)          | the rank-2 usage API                                                                      | none                              | the same                                                |
| Any account, where the device enabled them                          | then `agent_screen` (`agent-screen-enabled`), then `browser_page` (`browser-enabled`)     | no quota; a process or a page     | the same, under their own pacing                        |
| Claude setup token (`user:inference` only)                          | `anthropic.unified_probe` (rank 5), after any enabled browser page                        | **one minimal inference request** | only within the probe's bounds (below)                  |
| API keys, Gemini API key, no limit source                           | none: the proxy's headers when used                                                       | -                                 | nothing to do                                           |

An account with an OAuth login gets free, immediate refresh through its usage
API; a setup-token account gets the bounded probe only. For an account the
operator checks often, an OAuth login is the better credential.

**The setup-token probe.** `anthropic.unified_probe`
(`ah_account_limits::probe::AnthropicUnifiedProbeCollector`, rank
`quota_probe`) supports exactly one account type: limit provider `anthropic`,
credential kind `long-lived-issued-token` (a `claude setup-token`), with an
`authorization` header. It never serves a Claude OAuth login (whose usage
API is free) or an API key. One collection is one request:

- `POST https://api.anthropic.com/v1/messages`, with the account-bound
  `authorization: Bearer <setup token>` header that `provider_headers` builds
  and the fixed headers `anthropic-version: 2023-06-01`, `anthropic-beta:
oauth-2025-04-20,claude-code-20250219`, `user-agent: claude-cli/2.1.300
(external, cli)`, `x-app: cli` and `content-type: application/json`;
- the body `{"model": "claude-haiku-4-5", "max_tokens": 1, "system": "You are
Claude Code, Anthropic's official CLI for Claude.", "messages": [{"role":
"user", "content": "ping"}]}`: the smallest request there is (the model and
  prompt of `ah_credentials::cdp_mint::probe_organization`), carrying the
  client identity a Claude subscription credential is served with: Claude
  Code's system prompt, its betas and its agent string, as the proxy's
  subscription mode (`llm_api_proxy::subscription_mode`) sends them with a
  subscription token. (AL25 review: the first build sent only the OAuth beta,
  as the minting probe does, which no live run has confirmed; a request
  without Claude Code's identity is reported to be refused for such a
  credential.) Which of that identity the API requires on the smallest model
  is **U**; the live step confirms the request is served.
- The answer's headers go through the proxy capture's own path: the header
  table `ah_account_limits::headers::read_limit_headers` and
  `HeaderWindow::into_observation`, so the windows are `proxy_header`
  observations read exactly as the proxy reads the account's own traffic,
  except that their `source_detail` is `setup-token-probe` rather than the
  `anthropic-ratelimit-unified` family (see [Counting probe
  calls](#counting-probe-calls)). A `200` and a `429` are both
  read (a limited account's `429` carries the `rejected` status and the
  reset); `Retry-After` backs the probe off. The response body is drained up
  to 64 KiB and discarded unread; nothing of it, and no header value, is
  logged. A `401` stops the probe for the account until its credential
  changes (`Invalid`); a `403` is `no_usage_scope`; a 5xx or another status
  is a transport error with exponential backoff. A `200` or `429` with no
  unified header records no window and is a transport error of code
  `no_limit_headers` (exponential backoff), so a provider that stops sending
  the headers is not probed again every interval.
- **No proxy process.** The daemon makes the call itself rather than through
  a running `llm-api-proxy`: the daemon is not a proxy client, a proxy would
  add a process and a credential hop for no extra fidelity, and the code that
  turns the headers into windows is the proxy's. (Deviation from the
  operator's wording "through the proxy", recorded in AL25.)

**Its bounds** (`[credentials.account-limits.probe]`; the defaults follow
`fallback-exercise.device-class`, the one key that makes a device a
development machine, AL23):

| Key                | Production default | Development default | Applies to                                         | Security-critical                                    |
| ------------------ | ------------------ | ------------------- | -------------------------------------------------- | ---------------------------------------------------- |
| `enabled`          | `false`            | `true`              | unattended probes (a stale turn)                   | `BoolSafe(false)`: a repository may only turn it off |
| `min-interval`     | `1h`               | `15m`               | every probe of one account, `--refresh` included   | `TrustedScopesOnly`                                  |
| `stale-after`      | `6h`               | `1h`                | unattended: the newest window's age (or no window) | `TrustedScopesOnly`                                  |
| `max-per-day`      | `4`                | `48`                | unattended probes per device, rolling 24 h         | `TrustedScopesOnly`                                  |
| `exclude-accounts` | `[]`               | `[]`                | every probe (`claude:<name>` or the bare name)     | `GrowIsTightening`: a repository may only add        |

- **Why off in production.** A probe spends quota from the very window it
  reads, which AL-AREQ11 exists to prevent; an operator near a limit should
  not lose a request to the dashboard by default. A production operator can
  still read a setup-token account on demand (`--refresh`), and can turn
  unattended probes on with one trusted key. Development devices, where the
  operator wants the dashboard live while working on Agent Harbor, probe a
  stale account once an hour at most, and at most 48 times a day across all
  accounts.
- **Spending bound.** Per account at most `24h / min-interval` probes a day
  (24 in production with `--refresh` in a loop, 96 on a development device),
  each of at most one output token and a handful of input tokens; per device
  at most `max-per-day` unattended ones. Manual probes count toward the day's
  total but are not refused by it.
- **An explicit refresh always may probe** (`--refresh`, `refresh-usage`, the
  WebUI button, the refresh POSTs): it is operator-initiated, so
  `enabled = false` does not refuse it. It is still refused, with `409`, for
  an opted-out account (`no_collector`, `detail: probe_excluded`) and within
  the account's `min-interval` (`backoff`, `until_ms` the end of the
  interval, `detail: probe_min_interval`).
- **Never for an unhealthy credential.** No probe runs while the probe is
  stopped (a `401`) or backing off for the account, while the registry status
  of the account is not `active`, or while `ah credentials verify` is backing
  off after failures (`telemetry.next_verify_after` in the future with
  `consecutive_failures > 0`). Such an account is refused with
  `credential_unavailable` and `detail: credential_unhealthy`.
- **Configuration errors.** A probe duration that is not a duration or is
  under a minute, a `max-per-day` that is not a whole number, and an
  untrusted scope's value are reported by key and scope (never the value)
  and the class default applies, as for the fallback exercise.

**Counting probe calls.** <a id="counting-probe-calls"></a> The probe is the
one collector that spends model quota, so its calls must be countable. Every
window it records carries `source = proxy_header` (so every reader that ranks,
labels or freshness-checks by source treats it as the header reading it is,
and the CLI and WebUI still say `proxy`) and `source_detail =
setup-token-probe`; the proxy's own reading of the same headers keeps
`source_detail = anthropic-ratelimit-unified`. The in-memory per-day count of
the scheduler (`probe_runs_today`) is reset by every restart and only bounds
unattended probes, so the stored rows are the record. One call stamps all of
its windows with the same `observed_at_raw_ms`, so a call is a distinct
`(device_id, observed_at_raw_ms)`. Calls per account per UTC day, on a device
(SQLite) or on a hub (PostgreSQL), read-only:

```sql
-- SQLite
SELECT account_id, date(observed_at_ms / 1000, 'unixepoch') AS day,
       COUNT(DISTINCT device_id || ':' || observed_at_raw_ms) AS probe_calls
FROM account_limit_observations WHERE source_detail = 'setup-token-probe'
GROUP BY account_id, day ORDER BY account_id, day
```

```sql
-- PostgreSQL
SELECT account_id, to_char(to_timestamp(observed_at_ms / 1000) AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day,
       COUNT(DISTINCT device_id || ':' || observed_at_raw_ms) AS probe_calls
FROM account_limit_observations WHERE source_detail = 'setup-token-probe'
GROUP BY account_id, day ORDER BY account_id, day
```

Add `AND org_id = '<org>'` on a multi-tenant hub. Properties the count relies
on, each pinned by a test:

- **History deduplication does not hide a call.** A reading equal to the
  latest one inside ten minutes is normally not appended to
  `account_limit_observations`. A reading whose probe-ness differs from the
  latest row's (a probe after the proxy, or the proxy after a probe) is never a
  duplicate, so a probe that reads the values the proxy just recorded still
  appears once. Two probes whose values are equal and fall within ten minutes of each
  other are still one history row, so the count is exact only while probes of an
  account are more than ten minutes apart. With the defaults (`min-interval` of 15
  minutes or more) one device satisfies that; a `min-interval` configured under ten
  minutes, or two devices probing one account at once (history deduplication
  compares against the account's latest row whichever device wrote it), can
  undercount.
- **A refused call counts.** A `429` carries the windows and is recorded; a
  call that fails (`401`, `403`, `5xx`, transport, no headers) records no
  window and is **not** in this count. The count is of calls that returned
  readings; a failed call spent no more than the request it made.
- **Counts thin out with age.** History retention (AL18, above) keeps every row for
  48 hours, then the last row of each hour per window up to 30 days, then the last
  row of each day up to 180 days, and it does not favour probe rows: an hour whose
  last row is a proxy reading loses that hour's probe row. The count is exact for
  the last 48 hours and a lower bound beyond them, so read it daily and keep the
  results rather than querying back months.
- **Raw timestamps are per database.** A row pulled from another device carries the
  skew-corrected time as `observed_at_raw_ms`, so compare counts, not raw values,
  across a device's database and the hub's.
- **A `429` without the unified headers records nothing**, like any other failed
  call, so such a refused call is not counted either.
- **No migration.** Rows recorded before the tag existed carry
  `anthropic-ratelimit-unified` and stay as they are; counts start at the
  release that carries the tag. Nothing rewrites old rows, and a reader that
  needs "probe or proxy" before then cannot tell them apart.

**In-flight refreshes.** <a id="in-flight-refreshes"></a> The scheduler keeps, in
memory, every refresh it is running per account (a scheduled, stale or
manual turn, the probe included; not a fallback exercise, which records
nothing): when it started, the collector it is calling and its trigger
(`scheduled`, `stale`, `manual`). A manual refresh is marked from the moment
its POST is accepted. REST serves it as an optional `refreshing` object on
the account (below), the CLI prints `refreshing…` with the age, and the WebUI
card shows "Refreshing… (started 12s ago)". Unattended refreshes also emit
`refresh_started` and `refresh_finished` on the SSE stream, with
`trigger` set and a `refresh_id` that no POST answered, so a client that
tracks its own refresh ids ignores them.

**The hook AL26 extends.** The stale turn is one function over the
account's ordered active-path chain (`AccountLimitsScheduler::stale_turn`
and `active_paths`), and every refresh reports to one in-memory activity
stream (`RefreshActivity`, `started` and `finished` with the trigger, the
collector, the outcome and whether the turn fell back). Milestone AL26
(AL-FALLBACK-TELEMETRY) builds on it with no change to the trigger, the
bounds or the surfaces specified here: see
[The fallback chain of an active refresh](#the-fallback-chain-of-an-active-refresh).

**Design linkage (CRED-SEL).** This cadence and the account-selection
decisions of [Credentials-Management.md](Credentials-Management.md) are one
design. OD-1 admits further quota-free reads to the collectors one
allow-list entry at a time; each such read joins the active-path chain above
with no further decision, and the staleness trigger is its cadence. OD-16
starts the selection modes at `off`, and the probe's production default is
off for the same reason; OD-3 keeps capture-all off, and the probe records
only the limit headers through the capture's own parser, never a body.

#### The fallback chain of an active refresh

Serves: AL-AREQ3, AL-AREQ4, AL-AREQ9, AL-AREQ10. Milestone AL26
(AL-FALLBACK-TELEMETRY), the operator's request of 2026-10-26
(`issues/2026-10-26-an-active-refresh-stops-at-a-failing-primary-path-and-the-webui-never-sees-a-refresh-begin-or-end.org`).

An **active refresh** is a stale turn (AL25) or an operator's refresh
(`--refresh`, `refresh-usage`, the WebUI buttons, the refresh POSTs). It
walks the account's active paths (`active_paths`) in this order:

1. `provider_api`: the quota-free usage API (rank 2);
2. `browser_page`: the provider's own usage page in the account's Agent
   Harbor browser profile (rank 4, `browser-enabled`), read and never
   logged into;
3. `agent_screen`: the agent's own usage screen (rank 3, source
   `agent_output`, `agent-screen-enabled`);
4. the setup-token probe (`anthropic.unified_probe`, rank 5). It spends one
   minimal request of quota, so it comes last (AL-AREQ11 and its one
   exception, AL25).

The browser page comes before the agent screen here because the
operator's expanded-collection design orders them so: the page is what the
provider itself shows the operator, and the agent screen starts an agent
process. A scheduled turn (AL10, `refresh-enabled`) and the fallback
exercise (AL23) keep the rank order (`agent_screen` before
`browser_page`). Neither is an active refresh, and the exercise's "then the
cheaper candidate" is stated in rank terms. A scheduled turn whose primary
failed still reaches the chain within the same tick, because the account's
stale turn runs after it and passes over the backing-off primary.

**Falling back.** As in AL25, a path that could not serve the account
passes the turn to the next one (a sign-out, a refused credential,
`unsupported`, `no_usage_scope`, an expired access token). On an active
refresh, a path that **failed** passes the turn on too: a transport failure
(a timeout, a connection error, a 5xx or another status), a throttle or a
drift. Each failure is recorded first, exactly as for any failed
collection: the failed path gets its backoff, its `last_outcome`, its
`last_error_code` and its AL22 breakage judgement. The next path then runs
under every rule that binds that path:

- its standing (stopped or backing off);
- its own pacing (the browser's one run per device and 15 minutes per
  account, the agent screen's 15 minutes per account);
- the per-host cap, the browser profile lock and the shared throttle state;
- for the probe, AL25's bounds. Unattended probes need `probe.enabled`,
  `stale-after` and a run left in `max-per-day`; every probe needs its
  `min-interval`, the account not excluded and a healthy credential.

In a stale turn the per-host cap of one path ends the turn, as in AL25; an
operator's refresh goes on to the next path, as in AL11. Nothing is retried
within the turn, and a failed path is not called again before its backoff
ends. That holds across overlapping refreshes of one account too (an
operator's refresh and the stale turn): a path without its own pacing is
judged again under the per-host lock, and when another run attempted it
meanwhile and left it backing off, this run passes it over instead of
calling it.

A manual refresh walks the same chain. Its POST is accepted when any path
can run now, the probe included (within its manual bounds) when it supports
the account. Its `refresh_finished` names the path that ended the refresh.
When no path served, the outcome is the last transport failure, throttle or
drift on the chain, as before AL26 when that path was the only one; with
none, the refusal of AL11 (a sign-out, a refused credential, no collector)
stands.

**The record of a refresh.** The scheduler keeps two records per account, in
memory: the account's **last refresh**, and its **last fallback** (the most
recent refresh that fell back). A record is written when a turn (scheduled,
stale or manual) called at least one path. It holds:

- `finished_at_ms` and `trigger`;
- `attempts`, in order. First, every path the turn passed over because its
  last run failed and it is still backing off or stopped (`called: false`,
  with that run's outcome). Then every path the turn called, each with its
  `collector`, its `source` (`provider_api`, `browser_page`, `agent_output`,
  or `proxy_header` for the probe), its outcome and its error code (a fixed
  identifier such as `status_5xx`, never a message);
- `served_by` and `source`: the path that served the account, absent when
  none did;
- `outcome`: `ok` when a path served, otherwise the outcome of the last path
  called;
- `windows`: how many windows were recorded;
- `fell_back`: a path ran after another path of the chain failed, could not
  serve the account, or was passed over.

A restart forgets both records; each path's own outcome stays in
`collectors[]`. REST serves them as `last_refresh` and `last_fallback` on the
account (in the list, the one-account route and the SSE `snapshot`). The SSE
stream sends `refresh_recorded` (`{account_id, last_refresh,
last_fallback?, now_ms}`) whenever a record is written. Neither record holds
a value read from a provider, a URL, a message or a token.

**Breakage reports of a fallback taken.** Every failure on the chain is a
failed collection of its own path, judged by AL22's rules. A drift is
reported. A persistent HTTP failure is reported under the handoff's rules.
The excluded outcomes are never reported. A failure of the fallback itself is
judged the same way, under the fallback's own collection path
(`browser_page`, `agent_output`).

A fallback taken because the primary **failed** (a drift, a throttle, a
transport failure, or a refused credential) is also handed to
`SchedulerBreakage::observe_fallback_taken`. An expired access token does
not count as such a failure. Report contract v1 has no error class for "a
fallback was taken", and this campaign adds none, because the classes belong
to the Breakage Ingestion API's owner. While
`ah_rest_server::account_limits::breakage::REPORT_FALLBACK_TAKEN` is
`false`, that hook therefore builds nothing. AL23's disagreements wait behind
`REPORT_FALLBACK_DISAGREEMENTS` in the same way. The proposed class is
recorded for the owner in
`issues/2026-10-24-the-breakage-ingestion-account-limits-handoff-describes-the-collectors-before-al22.org`:
`fallback_taken`, with the primary's collection path and surface and no
`changed_fields`.

A random exercise (AL23) is not a fallback taken: it records nothing and is
judged only for its own failures. The probe has no registered surface, so
its failures stay unreported (AL25 deviation 4).

**The WebUI refreshes live.** The daemon's stale turn is the WebUI's
auto-refresh: the page never asks for a refresh on its own. It shows each
refresh while it runs, and its result when it lands, from the SSE stream:

- `refresh_started` sets the card's "Refreshing… (started 4s ago)"; for
  unattended runs the event now also carries the `collector`;
- `refresh_finished` clears it, unless another run of the account the page
  saw start (by `refresh_id`) is still open, such as an operator's refresh
  overlapping the stale turn; the mark then shows the earliest open run;
- `window_updated` moves the meters;
- `refresh_recorded` updates the card's last-refresh line.

A page that opens while a refresh runs reads it from the list's
`refreshing`.

The page does not POST a refresh of a stale card when the card is viewed. A
POST is an operator's refresh: it skips rule 5, it may probe a setup-token
account whatever `probe.enabled` says, and `auto-refresh-after` does not
bind its paths. A page left open, or several pages, would turn every view
into unattended calls outside AL25's bounds. Viewing the page therefore
costs nothing, and the Refresh button stays the explicit way to ask.

☐ **Superseded when AL53 lands** ([Refresh on view](#refresh-on-view-al53-planned),
AL-AREQ14): opening the page asks for a refresh of its stale and no-data
rows. It does not do so with a manual-refresh POST, for the reasons above:
it uses a separate trigger, `view`, that keeps the unattended bounds.

#### Refresh on view (AL53, planned)

☐ Planned. Serves: AL-AREQ14, AL-AREQ3, AL-AREQ7, AL-AREQ11. Milestone
AL53 (operator, 2026-11-04).

**Why the stale turn is not enough.** AL25's stale turn already refreshes
an account that has no window yet, or whose reading is stale or rolled over
(`AccountLimitsScheduler::stale_reading`). It runs on the 30-second tick of
the device daemon that holds the account. Two of its gates delay it: the
newest reading must be at least `auto-refresh-after` (15 minutes) old, and
each path is called again only `auto-refresh-after` after its last attempt.
Neither surface asks for anything: the WebUI page says it "never POSTs a
refresh on its own" (`webui/app/src/pages/account-limits/account-limits-page-vm.ts`), and
the TUI's `AccountLimitsApi` has no refresh method
(`crates/ah-tui/src/account_limits/mod.rs`). So a row can stay "no data yet"
or stale for up to a quarter of an hour after the operator opens the page.
That holds for an account whose first attempt failed, for one that was just
added on another device, and for one whose stale turn is off
(`auto-refresh = false`).

**Which rows refresh on view.** At the surface's clock, with the
classification of [Staleness and presumed resets](#staleness-and-presumed-resets):

1. **no data**: the account has a limit source and no window yet
   (`dense::awaits_first_observation`, the "no data yet" row);
2. **rolled over**: an account-wide window shows "reset at 14:05" (AL51);
3. **stale**: any shown window classifies `stale`.

These are excluded:

- a `held` window, which holds until its reset;
- an account with `no_limit_source`;
- an account whose served `refreshing` is set on any device (the fleet
  view's in-flight refreshes, AL39);
- a dead account ([Dead accounts](#dead-accounts-al55-planned)).

The surface sends the list in this order: no data, then rolled over, then
stale with the oldest reading first. The per-host cap then serves the rows
the operator most lacks first. The daemon classifies each account again
with its own rows. It drops any account that is no longer a target, or that
it does not hold (not in its registry), and lists it in `skipped` with
`not_stale` or `not_held`.

**The trigger `view`.** A new route, `POST /api/v1/account-limits/refresh:view`,
takes `{"accounts": ["<agent>:<name>", …]}` (at most 500 ids) and answers `202` with
the existing `AccountLimitsRefreshAccepted` shape (`refresh_id`, `accounts`,
`skipped`). It is a separate route, not a field of `POST /refresh`. An older
daemon ignores an unknown body field, so a `trigger` field there would run
a manual "Refresh all" of every account. An older daemon answers the new
route `404`, and the surface then does nothing. A view refresh is
unattended work done on the operator's behalf, so it keeps the stale turn's
bounds, not the manual refresh's:

- it walks the account's active paths
  (`AccountLimitsScheduler::active_paths`) with the stale turn's rules: a
  path stopped by a sign-out or backing off is passed over, and the
  setup-token probe runs only where the unattended probe is allowed
  (`unattended_probe_allowed`: `probe.enabled`, `stale-after`,
  `max-per-day`). An explicit refresh may always probe; a view refresh is
  not explicit;
- in place of `auto-refresh-after`, it has its own spacing, `view-refresh-after`
  (2 minutes, proposed for Open Question 26, which is open). An
  account whose last view
  refresh started less than that ago is skipped with the new reason
  `recent` and the time the spacing ends. A path whose last attempt is
  newer than that is not called again. It does not wait the 15 minutes the
  stale turn waits;
- the newest reading's age is not a gate: a no-data, stale or rolled-over
  account is refreshed on view whatever its age;
- rule 5 is not applied, as in a stale turn, and no fallback exercise runs;
- it is recorded as trigger `view` (`RefreshTrigger::View`, wire `view`) in
  `refreshing`, `last_refresh`, `refresh_started` and `refresh_finished`.

It works whether or not `refresh-enabled` and `auto-refresh` are on: Open Question 26 proposes that it is on by default and independent of `auto-refresh`. Its own key,
`credentials.account-limits.refresh-on-view` (default `true`;
`BoolSafe(false)`, so a repository may only turn it off), turns it off.
`false` restores today's behaviour: the route answers `202` with every
account `skipped` as `disabled`.

**Per-host caps.** These are unchanged: at most one call in flight and six
calls a minute per limit-provider host and device. The accepted accounts
run one after another on a background task, like an accepted "Refresh all"
(`ManualRefresh::spawn_run`), and wait for the cap as AL44's
`run_within_host_cap` does, at most `HOST_CAP_WAITS` (2) times. Then the
account ends `host_cap`, and the next stale turn reads it. With many
accounts on one host (every Claude account shares `api.anthropic.com`), the
first six are read within a minute and the rest follow at the cap's pace.
The rows update one by one as they land.

**No duplicate refreshes.** A refresh is deduplicated at three levels:

- _on the device._ `ManualRefresh` keeps one in-flight mark per account
  (`claim`, `running`). A second POST for an account it is refreshing
  answers that refresh's id, and "Refresh all" lists it as `in_progress`.
  That mark covers manual refreshes only. The scheduler's own stale and
  scheduled runs are in `AccountLimitsScheduler::in_flight()`, which
  `running` does not consult. Today two concurrent runs of one path are
  stopped only under the host lock, for paced paths and for a path that a
  run left backing off (`scheduler.rs`, the re-judgement before a call). A
  view refresh therefore checks both sets: an account with any run in flight
  (manual, stale, scheduled or view) is skipped `in_progress`, and the
  surface's row shows that run's "Refreshing…". The view's own accounts are
  claimed in the same in-flight map, so a manual POST during a view refresh
  answers its id;
- _across tabs and surfaces of one device._ Every WebUI tab, the Electron
  window and the TUI on a device reach the same daemon. `view-refresh-after`
  makes a reload, a second tab or the TUI opening right after the WebUI
  cost no second call: the account is skipped `recent`;
- _across devices._ The surface leaves out accounts that the hub's view
  shows refreshing on any device. Two devices that both hold an account
  and open a page at the same moment may still both refresh it, each
  within its own cap. This is accepted: it is at most one call per device
  per `view-refresh-after`, and the hub's merge rule keeps one reading.

**When a surface sends it.** Once per page open, after the first list is
drawn. In the WebUI that is the mount of `/portal/account-limits`, including
an in-app navigation to it. If the tab is hidden at mount
(`document.visibilityState`), it is sent when the tab is first shown. It is
not sent on a stream reconnect, on the 60-second polling fallback, on a
sort or filter change, or when the local fallback banner turns into the
hub's view. A page left open sends nothing more: the stale turn keeps it
current. In the TUI it is sent when the limits page opens (`F7`, the Limits
button), not on every redraw. The TUI's `AccountLimitsApi` gains
`refresh_on_view(account_ids)`, a no-op by default. The binary that builds
the page's reader wires it to the local daemon's route, with the
connection-bound GUI token that `ah credentials status --refresh` uses. It
never starts a daemon to do so. The CLI does not refresh on view: a plain
`ah account-limits` or `ah credentials status` stays a read, since scripts
call them in loops (`--refresh` stays the explicit way).

**The table first (testable).** A surface draws the table from the list
before it sends the view refresh, and nothing it draws waits for the
refresh's answer. The WebUI sends the POST from an effect after the first
render of the rows and does not await it in any render path. The TUI
sends it from the page's feed task after the first `Snapshot` message,
not before. The daemon answers the POST without a provider call: it only
classifies, claims and spawns. A refresh that never answers, or that
answers `404`, `409` or `503`, leaves the table as drawn.

**The row while it refreshes.** An accepted row reads "queued" in its
Data cell until its turn starts, then "Refreshing…" with the pulsing dot
(`refresh_started`, as in AL26), then its new reading and age
(`window_updated`, `refresh_finished`). A row the view refresh skipped
keeps its cell. A view refresh is not the operator's request, so it adds
no row note in red or amber. The row's detail line says "Not refreshed on
open: backing off until 14:32". A view refresh that ends with no reading
says so in the detail only. In the TUI the Data cell reads `queued` and
then `refreshing…`.

**Hub-served views.** A hub runs no scheduler, so it answers the route
`503`, as it answers the refresh POSTs (Open Question 18). There are three
cases:

- _The WebUI served by a device daemon_ (the usual case, relaying the hub's
  view). The daemon refreshes the accounts it holds. An account that only
  another device holds is skipped `not_held` and refreshes on that device's
  stale turn. Its row is unchanged, and its detail names the device of its
  last refresh, as today.
- _The hub's own WebUI._ The `503` is remembered for the page's life: no
  retry, no banner and no row note. The rows stay as the hub serves them.
  The toolbar's existing "No refresh is possible here" wording
  (`refreshFailureMessage`) is the only message, and it appears only if the
  operator presses Refresh.
- _The TUI_ reads the hub directly (AL43) but refreshes through its own
  device's daemon. It has the same `not_held` case, and it has nothing to
  refresh when no daemon is reachable.

**Relation to AL25 and AL44.** The stale turn is unchanged and keeps the
page current while it is open. A view refresh is the same walk, earlier,
for the rows the operator is looking at. "Refresh all" (AL44) stays the
operator's explicit refresh of every account. It skips rule 5, may probe,
waits for the cap and notes every skipped row. A view refresh never
replaces it and never shows its row notes.

#### Never logs in

The guarantee has a structural part and a behavioural part, and the tests
say which is which.

- **Structural, for the model and the rank-1 and rank-2 collectors.** They
  live in `ah-account-limits`, which does not depend on `ah-credentials`,
  where `login_driver.rs` and `RefreshOrchestrator` live (both re-exported
  at that crate's root, so a source grep for module paths would miss a
  `use ah_credentials::LoginDriver…`). AL1 adds a test that reads
  `cargo metadata` and fails when the dependency closure of
  `ah-account-limits` contains `ah-credentials` or any crate that depends
  on it. A collector in that crate cannot name a login driver, and it never
  receives a refresh token (see [Collectors](#collectors)).
- **Behavioural, for the scheduler, the browser collector and the
  agent-screen collector.** The scheduler (in `ah-rest-server`) and the
  browser and agent-screen collectors (in `ah-cli`, which launches the
  agents) live in crates that can reach the login drivers. Their guarantee is that
  they never call them: the scheduler holds no `RefreshOrchestrator` and no
  escalation surface, and the tests drive them against fixtures that answer
  with a login page or a 401 and assert that no login flow, input event or
  form submission happened. These tests catch a regression on the paths
  they drive. They do not prove that no other path exists, and the spec
  does not claim they do.

### Collector health

Serves: AL-AREQ9, AL-AREQ10, AL-AREQ11.

Providers change their pages, screens and response bodies without notice,
and they run A/B tests and canaries, so two accounts can see different
shapes on the same day. Three mechanisms keep the collectors honest about
this: each parser recognises the variants it knows and refuses the rest
(AL24); a small share of refreshes also exercises a fallback, so that a
broken fallback is found before it is needed (AL23); and an operator who
opts in reports breakage to the maintainers (AL22).

#### Variant recognition

A **variant** is one known shape of a surface: a version of a page, a
screen layout of an agent version, a form of a response body. It applies
to:

- the browser collectors (the in-page JSON and the DOM, AL13);
- the agent-screen collectors, both routes (AL19);
- the five usage body parsers (AL8's three, AL14's two), which today know
  one variant each, `v1`, and the `loadCodeAssist` answer the Code Assist
  collector reads before the quota (`load_code_assist_v1`, a variant of the
  same surface).

The header parser has no variants: a header's name is its schema, and an
absent family yields no reading rather than a different one. The
agent-message patterns of AL19b are variants of their agent's message
surface, but only behind an anchor: a line that does not start with the
agent's anchor is ordinary output, not drift; an anchored line that no
pattern of the agent's version recognises, or whose pattern does not parse,
is drift (amended by AL19b: unknown message shapes are reported, opt-in,
as identifiers only; see [Rank 3: agent output](#rank-3-agent-output)).

The rules:

1. **Declared.** Each parser declares its known variants as a static list,
   each with an id, a recogniser and a parse function. Each id is
   registered for its surface in the breakage registry
   (`ah_breakage_report::registry`, variant grammar `^[a-z][a-z0-9_]{0,23}$`),
   server first ([Breakage-Ingestion-API.md § Registry](Breakage-Ingestion-API.md#registry)).
2. **Recognised by structure, before any value is read.** A recogniser
   looks only at anchors: which JSON members are present and their types,
   which of the collector's logical page elements exist, the fixed labels
   and layout markers of a screen. It never reads a value. An agent's
   version is a hint for which variant to try first, never a proof: a
   version with no variant of its own still parses when the anchors of a
   known variant match, because vendors often leave a screen unchanged.
3. **Exactly one.** If no variant matches, the collection yields
   `Drift` with `error_class = unknown_variant`. If more than one matches,
   it yields the same: an ambiguity is never resolved by list order. A
   test proves that the fixture of each known variant matches exactly one
   recogniser.
4. **Then parsed strictly.** A recognised variant whose parse fails yields
   `Drift` with the field class (`missing_field`, `type_mismatch`, …) and
   `variant = <id>`.
5. **No partial reading.** A collection that ends in `Drift` records no
   window, not even the windows that parsed: a window read from an
   shape that did not parse in full may carry the wrong label. This extends the existing
   body-parser rule ("yields `Drift` and records nothing").
6. **Visible.** The collector state gains `last_variant` (the id, or
   `unknown`). REST lists it in `collectors[]`, and
   `ah credentials status <account>` prints it beside the collector's
   outcome. The WebUI dashboard card does not show it: it is a collector
   diagnostic, read through REST and the CLI. A change of variant for an
   account is logged at info level, with the two ids only.
7. **A/B tests and canaries.** Each shape a provider serves to some
   accounts becomes a known variant once it is added, so accounts on
   different arms both parse. An unknown variant on one account affects
   only that account's collector. Variants are never removed
   automatically; the registry is append-only, and retiring one is a code
   change that deletes its fixture.
8. **Adding a variant** is one fixture (the recorded shape with invented
   values), one recogniser, one parse function and one registry entry.

**Optional members (AL27).** A member a body may or may not carry, whose absence says only that
the account or the backend lacks a feature (today the ChatGPT body's `rate_limit_reset_credits`
and the Anthropic body's `cedar_ember` and `juniper_tide`, [Banked resets](#banked-resets)), is
read after the variant's strict parse and outside it, so rule 5 applies to it alone: a present
member of an unknown shape is a drift of that member (the recognised variant's id, the member's
path and class), its row is left out, and every other window of the body is recorded. Its
recognition is the member's presence; no variant changes and no id is registered. A collection
with such a drift succeeds (outcome `ok`, no drift backoff), and the drift is reported like any
other (`CollectedLimits::member_drifts` in the scheduler; the proxy reports it at once).

#### Fallback exercise

A fallback that runs only when the primary path fails is tested only on
the day it is needed. With a configured probability, a successful
scheduled refresh therefore also runs one lower-ranked fallback for the
same account, compares the two readings, and records the result.

```toml
[credentials.account-limits.fallback-exercise]
# This device's class. Set it explicitly; it is never inferred from the build
# profile, a source checkout or the environment.
device-class = "production"    # or "development"
# Probability that a successful scheduled refresh also exercises one fallback.
# Unset: 0.0 on a production device, 0.2 on a development device.
# ratio = 0.0
# At most this many exercise runs per device per day.
max-per-day = 12
```

`device-class` is the only thing that makes a device a development
machine. An operator (or a developer's dotfiles) sets it on the machines
where they want early warning. `ratio` overrides the class default; a value
outside `[0, 1]` is a configuration error, and the resolved ratio is then 0. A repository's `.agents/config.toml` must not raise either, because a
raised ratio means more unattended provider traffic from the operator's
accounts. Both are declared with `security_critical_keys!` in
`crates/ah-config-types/src/policy_floor.rs`, as the `[breakage-reports]`
keys are: `device-class` as `Monotonicity::Ladder(&["development",
"production"])`, so an untrusted scope may only set `production`, and
`ratio` as `Monotonicity::TrustedScopesOnly` (the macro has no numeric
order), so an untrusted scope's value is ignored and reported. `max-per-day`
is an ordinary key.

**Which refreshes.** Only a scheduled refresh whose primary collector (the
highest-ranked collector that ran for the account) succeeded. A manual
refresh never exercises: the operator is waiting for it. One Bernoulli
draw per qualifying refresh, from an injected random source.

**Which fallback.** The candidates are the lower-ranked active collectors
(`agent_screen`, `browser_page`) that are enabled on this device
(`collectors`, `agent-screen-enabled`, `browser-enabled`), support the
account, and are not backing off. The least recently exercised candidate
for the account runs. An exercise never enables a disabled collector and
never bypasses pacing, the per-host cap, the profile lock or the shared
throttle state; when pacing defers it for more than an hour, it is
dropped rather than queued.

**What happens to the reading.** The fallback's observation is compared
with the primary's and then discarded: it is written to neither
`account_limit_windows` nor the history. An exercise must not change what
selection and the dashboard read. The fallback's own collector state is
updated as for any run (`last_outcome`, `last_success_at_ms`,
`last_variant`), so the dashboard shows the fallback's health, and a
`Drift` backs it off and is reported like any other drift.

**Comparison.** For every `(window_kind, scope)` that the fallback's
`expected_windows` names:

- a window present in both readings agrees when `used_percent` differs by
  at most 3 percentage points, the reset times differ by at most the
  fallback variant's declared reset precision (at least 2 minutes; a screen
  that prints "in 3 hr" has hour precision), and both or neither are
  `limited`;
- a window whose reset falls between the two observations is skipped (it
  rolled over in between);
- a window the fallback should have produced and did not is a
  disagreement.

The outcome, `agree` or `disagree`, is stored as `last_exercise_outcome`
and `last_exercise_at_ms` in the fallback's collector state, and a
disagreement is logged at warn level with the window kind, the scope and
the name of the field that differed, never the values. Usage can move
between two readings, so one disagreement means little; after three
consecutive disagreements the dashboard shows "disagrees with
<primary collector>" on the fallback. Report contract v1 has no class for
a disagreement, so disagreements are not reported to the maintainers until
one is added ([Open Question 8](#open-questions)).

**Cost.** An exercise spends no model quota (AL-AREQ11). It does add
traffic: an agent-screen exercise makes one usage call through the agent,
and a browser exercise loads a page, which counts toward the provider's
anti-abuse budget for the profile. That is why the production default is 0.

**As built (AL23).** The keys are
`ah_config_types::account_limits::FallbackExerciseConfig`; the device
daemon resolves them from every configuration layer through the policy
floor (`resolve_fallback_exercise`), as the breakage-reports gate does, and
logs what the floor clamped or ignored, by key and scope only, when it
changes. The scheduler (`ah_rest_server::account_limits::scheduler`) draws
from an injected `ExerciseDraw` (`SeededExerciseDraw` in tests), and the
comparison is `ah_account_limits::exercise::compare`. Where this section
left a detail open, the implementation chose:

- **Bookkeeping.** "Three consecutive disagreements" needs a count and
  "disagrees with <primary collector>" a name, so the migration adds
  `exercise_disagreements` and `last_exercise_primary` beside the two
  planned columns. `last_exercise_at_ms` is written by every exercise run;
  `last_exercise_outcome` only by a run that read an answer (a drift or a
  throttle shows in `last_outcome` and leaves the last comparison as it
  was).
- **Due time.** An exercise leaves the fallback's `next_due_at_ms` alone (a
  `Retry-After` may only push it later): the fallback did not serve the
  account, so it stays due for the day the primary fails.
- **Waiting.** One exercise per account waits at a time, in memory, and
  compares with the newest successful primary reading; a primary reading
  with no window draws nothing. `max-per-day` counts the runs that started
  in the rolling 24 hours before; a run is counted (reserved) before it
  starts, in the same step as the check, because a tick runs several
  accounts' turns at once and a run takes a while, and a reservation whose
  run does not start is given back. A restart drops a waiting exercise and
  starts the count over.
- **The log line.** A disagreement's warn line names the window kind, the
  scope, the field and the two collector ids; it carries no value and no
  account id (the operator's own name for a login). The fallback's row in
  `ah credentials status` says which account it was.
- **Precision and windows.** A collector declares the reset precision of
  each variant (`AccountLimitCollector::reset_precision`, 2 minutes by
  default); every variant known today prints at least minutes. When the
  fallback declares no `expected_windows` (neither the agent-screen nor the
  browser collector does), the windows both readings hold are compared, and
  a fallback reading that shares none with the primary's disagrees.
- **Errors.** A `max-per-day` that is not a whole number is reported and
  the default applies. A TOML `ratio = nan` cannot reach the resolved JSON
  (JSON has no NaN), so it reads as unset.
- **Disagreement reports.** Behind
  `ah_rest_server::account_limits::breakage::REPORT_FALLBACK_DISAGREEMENTS`,
  which is `false`: no event is built for a disagreement.

#### Breakage telemetry

The contract, the consent gate, the daemon outbox and the sender belong to
[Breakage-Ingestion-API.md](Breakage-Ingestion-API.md) (§ Client, BI5 and
BI5b), and § Account limits handoff there is what this campaign implements
against (AL22). Reporting is configured only by that spec's
`[breakage-reports]` keys; account limits adds no key. With reporting off,
no event is built or submitted: the scheduler asks the gate before it builds
one, and a capture wrapper is handed the outbox coordinates only while the
gate is on and asks the daemon again before its first post and every five minutes. This section names,
per collection path, what account limits reports and from where, including
the two paths that postdate the handoff (the header parser and the agent
screens).

| Collection path | Surfaces                                                                                                                                                                                                                                            | Field paths                                                                                                                                                   | Submitted by                                                                                                  |
| --------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| `proxy_header`  | One per header family the parser reads: `anthropic.ratelimit_unified_headers`, `anthropic_api.ratelimit_headers`, `openai_chatgpt.codex_headers` (Codex limits and credits), `openai_api.ratelimit_headers`; no variants                            | The header name from the parser's table, lower-cased                                                                                                          | The proxy recorder, over the daemon's local outbox route                                                      |
| `proxy_body`    | The usage-body surfaces (`anthropic.oauth_usage`, `openai_chatgpt.wham_usage`, `google_code_assist.retrieve_user_quota`, `github_copilot.copilot_internal_user`, `openrouter.key`; AL20: `deepseek.balance`, `moonshot.balance`, `zai.quota_limit`) | Expected members only, built through `FieldPath` (`five_hour.utilization`, `limits[].percent`, `*.utilization` for a `seven_day_<x>` the provider names)      | The proxy recorder (`record_usage_body`), over the local outbox route                                         |
| `provider_api`  | The same surfaces (the AL20 collectors' among them, registered append-only, server first)                                                                                                                                                           | Expected members only                                                                                                                                         | The scheduler, in process                                                                                     |
| `browser_page`  | The AL13 page surfaces (`anthropic.claude_ai_usage_page`, …)                                                                                                                                                                                        | The collector's logical field (`usage_meter.used`; the JSON variants the expected member), never a selector                                                   | The scheduler, in process: the browser collector runs in the daemon                                           |
| `agent_output`  | One per agent screen (AL19), for example `anthropic.claude_code_usage`                                                                                                                                                                              | The driver's pattern id, one segment (`codex_status_limits_row`, `gemini_model_usage_row`); none for `unknown_variant`; never screen text                     | The scheduler, in process; `client.component_version` is the agent's version (`<agent> --version`)            |
| `agent_output`  | One per agent's limit messages (AL19b): `anthropic.claude_code_limit_message`, `openai_chatgpt.codex_limit_message`, `google_code_assist.gemini_cli_limit_message`; only an anchored message that does not parse                                    | The pattern's id, one segment (`claude_limit_line`, `codex_retry_at`, `codex_retry_in`, `gemini_limit_lines`); none for `unknown_variant`; never message text | The daemon's session output subscriber, in process; `client.component_version` is the session's agent version |

What is reported:

- every `Drift`, on every path, including one found by a fallback
  exercise (an exercise is not marked as such: no field exists for it and
  none is needed);
- on `proxy_header`, only a value the parser reads and rejects, for a
  header name of its own table: a unified `-utilization` outside `[0, 1.5]`
  (`value_out_of_range`) or not a number, and a reset its family's format
  does not read (`type_mismatch`: Unix seconds for the unified and the
  default Codex limit's headers, RFC 3339 for the API-key counters, a
  duration for `x-ratelimit-*`, the last only on an OpenAI account, since
  the surface is OpenAI's). Labels and `-status` values the parser
  deliberately ignores (see [Rank 1](#rank-1-passive-recording-in-the-proxy)),
  and the headers of a Codex limit id the provider names, are not breakage;
- the persistent HTTP classes, under the handoff's rules, on the provider
  API collectors only: `http_404` and `http_410` at once; `http_401` (a
  401, `Invalid`) and `http_403` (a usage endpoint's 403, `NoUsageScope`)
  only while the credential has not expired and a `proxy_header` or
  `proxy_body` observation of the account is less than an hour old (in the
  window history: a newer reading of the collector itself may hold the latest
  row);
  `http_429` from the third consecutive throttle (the scheduler never calls
  before `Retry-After`, so each one outlasted it); `http_5xx` once the
  backoff reached its 6-hour cap. An unexpected status with no rule
  (`http_other`) is not reported.

What is never reported: the outcomes the handoff excludes (`SignedOut`,
`Invalid` other than its persistent rule, `Unsupported`,
`CredentialExpiredAwaitingAgentRefresh`, transport failures without a
status), the requests collection mode refused (they stay in the local
collector state), and fallback disagreements (until
[Open Question 8](#open-questions) is answered).

How it is wired (AL22):

- A parser builds the drift detail where it fails
  (`ah_account_limits::breakage::DriftDetail`, carried by
  `CollectError::Drift` and by `UsageBodyError::detail`): the report's
  error class, the recognised variant or `unknown`, and the expected member
  as a `FieldChange`. A redirect is `unexpected_redirect` and a body over
  `MAX_USAGE_BODY_BYTES` is `body_too_large`, with no member. A page or
  screen failure that names no member names its route's logical field
  (`usage_meter`, `usage_json`) or the variant's pattern id.
- The scheduler judges every failed collection after saving the
  collector's state, on a spawned task (`ah_rest_server::account_limits::breakage`):
  only a reportable failure is taken further, only an open gate lets an
  event be built, and the event is counted in the daemon's outbox in
  process. The browser and agent-screen collectors run inside the daemon
  under the scheduler, so their events take this path too.
- A capture wrapper on the host (sink (a)) is handed the daemon's REST
  URL and a GUI token bound to the launcher's control connection
  (`AH_BREAKAGE_OUTBOX_URL`, `AH_BREAKAGE_OUTBOX_TOKEN`; removed from the
  agent's environment), only while the gate is on, and posts the event's
  wire form to `POST /api/v1/breakage-reports/outbox` from a background
  task with a bounded queue (`llm_api_proxy::breakage_outbox`). A refused
  token stops it; a full queue or an absent daemon drops the event.
- The long-running proxy's prepared sessions (`/prepare-session`) get the
  same coordinates (AL26). A launch that holds the lease (the gate is on)
  and records limits (its binding has a device id) sends them as the
  binding's `breakage_outbox` (`llm_api_proxy::breakage_outbox::
BreakageOutboxCoordinates`, whose `Debug` never prints the token), and
  the session's recorder reports through the same reporter. The lease stays
  with the launch, so the daemon revokes the token when the launch ends and
  the reporter stops; the reporter's poster ends with the session. The proxy
  runs outside every sandbox, so privacy rule 3 holds. `/prepare-session` is
  plain HTTP, so the launcher sends the coordinates, and mints the lease
  for them, only to a proxy on this host (`http://` to a loopback address,
  `llm_api_proxy::breakage_outbox::is_loopback_http_url`); a
  `--llm-api-proxy-url` naming another machine gets the binding without
  them. A `/prepare-session` field that does not parse is refused with the
  field's name and the kind of failure, never serde's message, which quotes
  the offending value.

Privacy rules, which restate the Breakage Ingestion API's non-negotiable
constraint (BI-AREQ2) in this subsystem's terms:

1. A drift detail is built by the parser at the point it fails, from its
   own static knowledge (`FieldPath::push_key` takes a `&'static str`).
   Nothing is derived from the body, the page or the screen afterwards.
2. No report carries a body, a header value, page or screen text, a CSS
   selector, a URL or query, an account id, an email, an organization
   name, a device id, a usage value, a reset time or a refused request
   path. The browser runtime's value-bearing `details` are never
   forwarded.
3. Events are submitted only by unsandboxed processes. A capture wrapper
   inside a sandbox (sink (b)) holds a session capability token, which the
   outbox route refuses so that an agent cannot fabricate reports under
   the operator's installation; such a wrapper's drift is therefore not
   reported, and the same drift is seen by unsandboxed launches and by the
   active collectors.
4. Volume is bounded by the client's hourly aggregation (at most 32 keys
   an hour, `occurrences` rounded down to a power of ten), so a passive
   path that fails on every response sends one report an hour. Each
   process also hands the daemon at most 10 of one event and 64 in all per
   hour (`ah_account_limits::breakage::ReportLimiter`), so a proxy that
   sees the same drift on every response makes a few local requests an
   hour, and its report says 10: on a passive path a larger count would
   only measure how much the agent was used.

### Multi-device synchronization

Serves: AL-AREQ5.

This section describes the push from every collection point to the server,
which [Hub as the source of truth](#hub-as-the-source-of-truth) calls the
**hub**, and the device's pull of the hub's rows into its local store. Both stay.
What changes with that section (⚠ AL39-AL43) is the display: surfaces stop
reading the device's merged copy and read the hub, and the copy becomes
selection's input and the surfaces' marked fallback. The "Offline" behaviour
below is today's, until AL40.

**Who observes.**

- The workstation daemon observes through its proxies, its scheduler and
  its sessions.
- Fleet executors observe through the per-session proxies of the sessions
  they run, and through agent output.
- The remote proxy (`llm-api-proxy serve-remote`) observes every proxied
  request of every device.
- Every observation carries `device_id`. On an enrolled executor that is
  `executor:<executor id>` (AL17 review: never the bare id, which a named
  REST client could bind first, since an executor id may be a well-formed
  REST device id; the colon is in no REST device id). On a workstation it
  is its device identity
  ([Executor-Enrollment.md §2.4.3](Executor-Enrollment.md)). For the remote
  proxy it is `proxy:<registration id>`: the id of the service token that
  pushes the proxy's registration (AL17, sink (c) above).

**Transport.**

- **Workstation daemon → server.** The daemon uses its existing server
  connection ([Remote-Mode.md §3.1](Remote-Mode.md),
  [Self-Hosted-Fleet.md §3.8](Self-Hosted-Fleet.md)). The credential comes
  from `server_access::resolve_server_access`: the stored `ah login`
  session, else the catalog entry's API key. The daemon calls:
  - `POST /api/v1/account-limits/observations:batch` with observations in
    `local_seq` order, since `last_acked_local_seq`;
  - `GET /api/v1/account-limits/sync/windows?changed_since=<cursor>` to pull
    the merged state (AL16; see "As implemented" below).

  **As implemented (AL16).** The worker is
  `ah_rest_server::account_limits::sync::SyncWorker`, which `ah-cli`'s
  `daemon::account_limits_sync` starts in every device daemon (never in a
  server, like the refresh scheduler). Its rules:
  - **Which server.** `credentials.account-limits.sync-server` is read from
    the **user** configuration only, the file that also holds the
    `[servers.<name>]` catalog it names, and is re-read before every round
    (no restart). A repository's or project's configuration cannot set it:
    it chooses where the operator's account names and usage go. A URL is
    refused: only a catalog entry carries the server's credential.
  - **Rounds.** Push every pending row in batches of at most 500, then the
    device's refreshed latest rows (see "Refreshed readings" under Clock
    skew), then pull. A round runs every 5 s while the server answers; after
    a failure the next one waits 1 s, 2 s, 4 s, … up to 30 s. A failed round
    leaves the cursor where the last acknowledgement put it, so the next one
    pushes from `last_acked_local_seq + 1` again; a replayed observation id
    is stored once.
  - **A device that lost its database** (or restored an older copy)
    numbers its observations again from where that copy stopped, under
    numbers the server already stores with other observations of the
    device. The server checks each batch: when a `local_seq` it uses is
    stored with a _different_ `observation_id` (a replay of the same
    observation is no conflict), it stores nothing and answers
    `409 {reason: "local_seq_conflict", resume_after_seq}`, its highest
    number for the device (stored or acknowledged). The device moves every
    unacknowledged observation by one offset, at least both its own highest
    number and `resume_after_seq`, so the order is kept and no two rows
    ever share a number, and posts them again in the same round; its later
    observations are numbered after them. An observation the server already
    holds under an older number is recognized by its id and stored once.
    Without the answer the unique `(org_id, device_id, local_seq)` would
    refuse every batch of the new database, for good (AL16 review).
  - **The pull** reads the server's _stored_ latest rows written after the
    cursor, with each observation's `local_seq` in the server's history
    (`AccountLimitSyncWindow`). The list route cannot serve it:
    `GET /account-limits` renders a window as shown at the response time (a
    rolled-over window reads 0 % and `unknown`), and merging rendered values
    would store readings no device made. The cursor is commit-ordered, not
    a timestamp (a writer stamps `updated_at_ms` before it commits, the
    hazard "Change detection for SSE" describes): every write of a latest row
    takes the next value of its organization's change counter
    (`change_seq`), incremented by an update of that organization's counter
    row in the same transaction, so writers of one organization commit in
    counter order on PostgreSQL as they do under SQLite's single writer. The
    pull serves rows whose `change_seq` is above the cursor, and the next
    cursor is the highest `change_seq` served. Each answer names the hub's
    `hub_generation`, an id the hub creates with its database and replaces
    whenever the database is restored; a device whose cursor was issued under
    another generation discards the cursor and pulls from zero. A row served
    twice merges as a no-op. A pulled row of another
    device with a `local_seq` is recorded as that device's observation; one
    without (a duplicate that refreshed the server's row) takes the latest
    row only. The device's own rows are not pulled back. The deliverable's
    alternative, a subscription to the server's SSE stream, is not used: a
    pull every 5 s keeps another device's reading within one round.
  - **Device identity of a REST credential.** The server takes the device
    from the credential, never from the payload: a named per-client API key
    ([Self-Hosted-Fleet.md §3.3](Self-Hosted-Fleet.md)), or an `ah login`
    session exchanged for one, names the client. The daemon names its device
    id ([Executor-Enrollment.md §2.4.3](Executor-Enrollment.md)) in the
    `X-AH-Device-Id` header; the first batch binds that id to the client
    (`account_limit_sync_devices.client_name`, migration
    `20261025000300_account_limit_sync_device_clients`), and a later batch
    naming it under another client is refused `403 device_bound_elsewhere`.
    A client binds one device id only (AL16 review: a unique index on
    `(org_id, client_name)`, migration
    `20261025000400_account_limit_sync_one_device_per_client`): a batch of
    the key, or of a session exchanged for it, naming another id is refused
    `403 client_bound_to_another_device`. Otherwise the holder of one key
    could post as any number of devices and take the ids of devices that
    have not posted yet, whose own keys would then be refused. No client
    binds the server's own device id (`device_identity_required`): the
    server stores its own proxies' observations and its registry's facts
    under it. A credential
    that names no client (the shared key, a per-user key, a hosted session),
    a missing header and a malformed id (anything but 1-128 lowercase
    hexadecimal characters) are refused `403 device_identity_required`. The
    binding is first-use and per organization: an operator who reinstalls a
    machine under the same machine id keeps its key; a new key for an old
    device id, or a new device id for an old key (a new machine id, or a
    second OS user), needs the binding row removed on the server, or a key of
    its own. Every refusal is logged to the `ah_audit` target.

- **Executor → server.** A new `ExecutorControl` pull-RPC method,
  `ReportAccountLimitObservations { executor_id, batch }`, on the executor's
  QUIC connection (`crates/ah-executor-control-proto/src/lib.rs`
  `PullRpcRequest`; Executor-Enrollment §6.3 says new executor traffic
  becomes `ExecutorControl` methods). The server answers with the
  cumulative ack. This is the append-ack contract of the event spool
  (`crates/ah-local-db/src/event_spool.rs`,
  `crates/ah-rest-server/src/gateway_event_ingest.rs`), applied to a small
  idempotent payload.

  **As implemented (AL17).** `PullRpcRequest` is the server → executor
  envelope (the server opens a stream and the executor's dispatcher
  answers), so the report is not one of its variants: it is the
  executor-initiated control message `ReportAccountLimitObservations
{executor_id, batch}` on a bidirectional stream the executor opens on its
  enrollment connection, as `RedeemCredentials` and
  `IssueRecordingUploadToken` are, answered on the same stream with
  `AccountLimitObservationsReported {acked_through_seq, clock_skew_ms}` or
  `AccountLimitObservationsRefused {code, resume_after_seq?}`. The payload
  types are `ah_executor_control_proto::account_limits` (the batch is the
  REST route's `AccountLimitObservationsBatch` as a JSON value, so the
  protocol crate stays free of the REST contract); the control-message
  variants are in `ah_connectivity::control_messages`. Its rules:
  - **Identity.** The gateway (`ah-cli`'s `agent::access_point`) passes
    the connection's SVID-proven executor id and organization to
    `ah_rest_server::enrollment::account_limits::report_executor_observations`,
    which stores the batch under `device_id` = `executor:<executor id>`
    (`executor_device_id`) exactly as
    the REST route stores a posted one (one transaction, the ack after the
    commit, the skew estimated per device, a replayed id stored once, the
    `local_seq` conflict). The `executor_id` the message carries is only
    the executor's claim, as `Heartbeat`'s is: one that differs from the
    SVID is refused `executor_mismatch`. The other refusals are
    `bad_request`, `unavailable` (a gateway without a database, or whose
    database login may not write the account-limit tables: PostgreSQL
    `insufficient_privilege` or `undefined_table`, as for a hosted gateway's
    `ah_executor_gateway`, the tables being unserved on a hosted server) and
    `internal`; the reason is logged to `ah_audit`, never told to the peer.
  - **The sender.** `ah server enrollment-agent` (the operator-installed
    multiplexer of a fleet executor) gives its pool
    `enrollment_pool::AccountLimitsReporting`: the executor's durable
    database (the daemon database, where its epoch fence lives and its
    sessions' proxies record) and this host's device id. While an
    enrollment is connected, the push-only `SyncWorker` of AL16 (its
    transport answers `pulls() = false`: an executor shows no dashboard)
    sends that device's observations after its cursor
    (`account_limit_sync_cursors`, server id `executor:<enrollment>`), a
    round every 5 s and a backoff after a failure; the cursor moves only
    after an acknowledgement, so a report lost with its connection is sent
    again on the next one. A `local_seq_conflict` renumbers the
    unacknowledged observations above `resume_after_seq`, as on a
    workstation. A gateway that takes no reports (one that answers
    `unavailable`, or closes the stream without an answer: a gateway older
    than AL17 cannot decode the message) is not asked again on that
    connection. The executor logs it once, and the next connection asks
    afresh; retried every round, it would log a refusal on both sides each
    time for as long as the connection lasts (AL17 review). A hosted
    deployment therefore stores no executor report; whether it should is
    open
    ([issue](../issues/2026-10-26-a-hosted-executor-gateway-stores-no-executor-account-limit-reports.org)).
    A workstation's own daemon does not report this way, even when it is
    self-enrolled: it sends its observations to a server only when its user
    configuration names a `sync-server` (AL16).

- **Remote proxy → server.** The same batch endpoint, with the proxy service
  token (sink (c) above).

**Batch payload.** Each element of the batch is `{observation_id, local_seq,
account_id, window or credential-facts fields, observed_at_raw_ms,
reset_basis}`. The batch carries `sent_at_ms`. A batch holds at most 500
observations. The server applies a batch in one transaction, and
acknowledges it only after commit. `observation_id` is unique, so a replayed
batch is a no-op. As built (AL16, AL17) a batch element is a window
observation; from AL39 the credential-facts rows, the registry roster and the
device status travel as the batch's own optional members, not as elements
(see
[Push: every collection point to the hub](#push-every-collection-point-to-the-hub)).

**Clock skew.** Every merge, on the server and on every device, compares
times on the server's clock, so that all of them pick the same latest row
(AL-AREQ4, AL-AREQ5).

- **The server estimates.** For each batch, the server computes
  `skew = received_at - sent_at_ms`. It keeps an exponentially smoothed
  value per device in `account_limit_sync_devices.clock_skew_ms`.
- **The server tells the device.** Every acknowledgement (the REST batch
  response and the `ExecutorControl` ack) carries the device's current
  `clock_skew_ms`. The device stores it in
  `account_limit_sync_cursors.clock_skew_ms`.
- **Both sides apply the same correction.** When `|skew| > 2 s`, the
  corrected `observed_at = observed_at_raw + skew`. `reset_at` values with
  `reset_basis = relative` get the same correction. Absolute provider
  timestamps (`resets_at`, `reset-at`) are left as they are, because the
  provider's clock produced them. A device applies its last acknowledged
  skew to its own observations before it merges them with rows pulled from
  the server, whose times are already on the server's clock. A device that
  has never been acknowledged uses 0, and so does a device with no
  `sync-server`; it has no other device's rows to disagree with.
- **Future rows are held back.** An observation whose corrected
  `observed_at` lies more than 60 s in the future of the database that
  receives it is stored in history with `future_skew = 1`, and never
  becomes the latest row.

A device whose skew changes re-merges its own latest rows with the new
value on the next acknowledgement, so its view converges to the server's
within one sync round.

**As implemented (AL16).** The server corrects a batch with its smoothed
estimate including that batch's sample, and acknowledges with that value.
The device gives its own rows of the acknowledged batch exactly that skew,
so they carry the times the server stored, and the rows recorded after the
batch the same skew as the best estimate until their own acknowledgement
(`AccountLimitStore::apply_acknowledged_skew`: a row's correction is
`observed_at_ms - observed_at_raw_ms`, a relative reset moves with it, an
absolute one stays). It then re-merges each affected window from its
history (the newest 500 rows that are not `future_skew`) and its latest row
when another device observed it. Once a device has a sync cursor, the store
corrects each of its own new observations by the cursor's skew when it
records it, and every "future" test on the device compares against its own
clock corrected by the same skew. A database with no cursor (a server, a
device with no `sync-server`) stores its own observations as recorded.

**Refreshed readings (AL16 review).** A device's repeated reading that only
advanced its latest row (deduplication keeps an unchanged reading out of
history for ten minutes) has no `local_seq`, so the history push never
carries it, and as first implemented the server's row of that window stayed
as old as the reading the device last appended, for up to ten minutes,
while the device's own was current. After the history batches each round
therefore sends the device's own latest rows that no history row holds, as
a batch's `refreshed` (only those the server has not acknowledged since the
daemon started): their times are on the server's clock already, so the
server stores them as they are, by the merge key, in the latest row only,
and another device pulls them as rows without a `local_seq`. A re-merge on
the device keeps such a row as a candidate unless it lies in the future of
the corrected clock (one recorded before the first acknowledgement on a
fast clock, which the server would hold back), so both sides keep the same
row.

**Merge rule** (the same pure function on the server and on every device:
`ah_account_limits::merge::merge_key(row)`). Each candidate row gets a key,
and the row with the greatest key is the latest. Because the key is
computed from one row alone and compared lexicographically, the rule is a
total order: the result does not depend on the order in which observations
arrive, which is what the AL1 property test checks.

The key reads each row's **evidence time** (AL57):

- a _live limited_ row (below) and a row without `request_elapsed_ms`:
  `evidence_at(row) = observed_at_ms`;
- any other row: `evidence_at(row) = observed_at_ms - request_elapsed_ms`,
  the moment its request was sent on the same corrected clock.

A provider decides a request's limit state when it admits the request, and
the answer's headers report that decision. So the answer to a request sent
before a limit was reached, arriving after the limit's own reading, is
older evidence than the limit, and it is ordered as such. A limited reading
keeps its `observed_at_ms` whatever its request's start: the refusal is
evidence of the limit when it is answered, and dating it back would let an
answer to a request sent between its start and its answer outrank it.

The key, compared component by component:

1. **Window instance**, `instance(row)`. For a kind with no fixed period
   (`credits`, `overage`, `other`), `0` for every row. For a kind with a
   period, with `bucket_ms` from the table below, the instance is computed
   from two values:
   - the _observation ceiling_,
     `ceiling(row) = floor(evidence_at(row) / bucket_ms) + 1`;
   - the _reset bucket_ `floor(reset_at_ms / bucket_ms)`, when the row has a
     `reset_at`.

   Then:
   - a **live limited** row, whose `status` is `limited` and whose
     `reset_at` is absent or later than its `observed_at`, takes
     `ceiling(row)`;
   - any other row with a `reset_at` takes the smaller of its reset bucket
     and `ceiling(row)`;
   - an **idle** row (AL44), a reading of the provider's usage API (source
     `provider_api`) that is not limited, with `used_percent` exactly 0 and
     no `reset_at`, takes `ceiling(row) - 1`, its observation's own bucket.
     Such a reading says that no instance of the window is open (the Claude
     usage API answers `{"utilization": 0.0, "resets_at": null}` between
     windows; a usage API states a reset whenever an instance is open). A
     0 % reading without a reset from any other source is not idle: a header,
     a page or an agent's screen may state no reset for a running window
     (the Grok page never states one), and were its 0 % idle it would outrank
     every later share of that source, however much newer. No key avoids
     that for an idle row: it must outrank a rolled-over row, which outranks
     a share without a reset, so it cannot also rank below a newer such
     share. Every instance that had already reset when it was observed is
     at most that bucket, so it replaces a rolled-over row on component 2;
     an instance whose reset falls in a later bucket, and a live limited row
     within its own bucket, keep their row. Exactly: an idle row replaces a
     row observed after it only when that row is neither live limited nor
     idle and either has no `reset_at` or resets in a bucket before the
     idle row's observation bucket; so a delayed idle reading never hides a
     newer live limited or idle row, or a newer reading of a window that was
     still open when the idle reading was taken. Like a row with a reset
     time, an idle row outranks every row that takes `i64::MIN` (a share
     with no `reset_at`), whichever was observed first. An idle row lifts a
     live limited row only when it is observed at or after the end `E` of
     the limited row's observation bucket. Before AL44 such a reading
     took `i64::MIN`, so a refresh that read the window idle reported `ok`
     and left the rolled-over row in place, presumed and then stale;
   - any other row without a `reset_at` takes the lowest instance (`i64::MIN`),
     so it never replaces a row that has a reset time or is live limited.

   `bucket_ms` is the shortest time between two resets of successive
   instances of that kind:

   | `window_kind` | `bucket_ms`             |
   | ------------- | ----------------------- |
   | `per_minute`  | 60 000                  |
   | `rolling_5h`  | 18 000 000              |
   | `daily`       | 86 400 000              |
   | `weekly`      | 604 800 000             |
   | `monthly`     | 2 419 200 000 (28 days) |

   Two successive instances reset at least one period apart, so their reset
   buckets differ, and the newer one wins. The readings of the newer
   instance are observed after the older one reset, so their ceiling also
   exceeds the older reset bucket, and the cap does not undo this. This
   stops a delayed batch from an offline executor from overwriting the
   current window with the previous one. Two readings of the same instance
   whose reset times straddle a bucket boundary (a relative reset converted
   on two clocks) fall in adjacent buckets; the reading with the later reset
   wins until a newer reading lands in the same bucket. That is
   deterministic, and it is wrong by at most the conversion jitter.

   **A newer limited reading is never hidden by an older one.** Every row's
   instance is at most its own ceiling, and the ceiling grows with
   `evidence_at`. A live limited row observed at `t` therefore has an
   instance at least as high as every row whose evidence time is before `t`
   (every row observed before `t`, and every answer to a request sent
   before `t`, AL57), and when the
   instances are equal it wins on component 2. This holds whatever the older
   row's status and reset time. The case it exists for is a 429 that says a
   window is limited but gives no reset time: without it, an older `ok`
   reading with a reset time would stay the latest row, and the dashboard
   would show a limited account as available. A limited row whose
   `reset_at` is at or before its `observed_at` reported an instance that
   had already reset; it is not live, and it is ordered like any other row
   with a reset time.

   The ceiling has a bounded cost. Let `E = ceiling(L) · bucket_ms` be the
   end of the bucket in which a live limited row `L` was observed. `L`
   outranks a later reading that is not live limited only when that
   reading's `reset_at` is before `E`, and such a reading has rolled over
   by `E`, or when it has no `reset_at` at all (the rule for rows without
   a reset time above), unless it is an idle reading observed at or after
   `E` (AL44). Every later reading whose `reset_at` is at or after `E`
   outranks `L`, and so does every later idle reading observed at or after
   `E`. Every reading of the next window instance has such a reset: it is
   at least one bucket after `L`'s observation. Every newer live limited
   reading outranks `L` too. The case this costs is a limit that
   lifts without a reset (a rejection the provider withdraws): the later
   `ok` readings of the same instance stay hidden until the instance
   resets.

2. **Evidence time** `evidence_at(row)`, exactly, with no tolerance.
3. **Corrected `observed_at_ms`**, exactly. It decides only between rows of
   equal evidence time, so for rows without `request_elapsed_ms` the order
   is the one before AL57.
4. **Source rank**: `provider_api` > `proxy_body` > `proxy_header` >
   `browser_page` > `agent_output` > `legacy_accounts_toml`.
5. **`device_id`**, the lexically _smaller_ winning.
6. **`observation_id`**, the lexically smaller winning. Observation ids
   are unique, so no two rows have equal keys.

**A late answer does not hide a limit (AL57).** Let `L` be a live limited
row observed at `t`, and `W` a reading of the same window that is not live
limited, whose request was sent at `s = evidence_at(W) < t` and answered
after `t`. `W`'s instance is at most `ceiling(W)`, which is at most
`ceiling(L)`; when the instances are equal, `L` wins on component 2. So `W`
never replaces `L`, in whatever order or batch the two arrive, and the
proof of "A newer limited reading is never hidden by an older one" above
holds with the evidence time in place of the observation time. A limit
the provider lifts shows once a request sent after `t` is answered:

- an early or banked reset opens a new instance, whose reset is a full
  period after `s` and therefore at or after `E`; its reading outranks `L`
  on the instance or, tied, on component 2 (`s > t`);
- a limit withdrawn within the same instance shows under the same bounded
  cost as before: at once when the instance's reset is at or after `E`,
  otherwise when the instance resets.

Rows stored before AL57, and readings from a source that sets no
`request_elapsed_ms` (every source but `proxy_header` today), have
`evidence_at = observed_at_ms` and keep their order unchanged; the
migration adds the column as `NULL` and re-merges nothing. A row's key
still depends on that row alone, so the merge stays a strict total order
independent of arrival order.

**A wrong clock cannot move a limit (AL57).** The reading carries a
duration, never a start time: the sender measures it from the moment it
sent the request to the moment it read the headers on one monotonic clock,
so no wall clock enters it, and the hub derives the start from the
reading's own skew-corrected `observed_at_ms`. A start in the future of the
hub, or later than the reading's observation, therefore cannot be
expressed: the evidence time is never after `observed_at_ms`, which is
itself held back as `future_skew` when it lies in the hub's future
([Clock skew](#multi-device-synchronization)). What a broken sender can
still send is an out-of-range duration, and its harm is bounded both ways:

- `request_elapsed_ms` must lie in `0..=MAX_REQUEST_ELAPSED_MS` (3 600 000,
  one hour, longer than any request the proxy waits on for headers). A value
  outside it is ignored, not refused: the hub stores the reading as if the
  member were absent (evidence time `observed_at_ms`, the order before
  AL57), stores the other elements of the batch, acknowledges the batch,
  and logs one warning per batch naming how many elements it ignored the
  member of. It does not refuse the batch, unlike a malformed element,
  because a sender keeps a refused batch and posts it again on every flush
  (`IngestBufferSink`), so one bad duration would lose the batch's good
  readings and hold back every reading behind it until the buffer drops
  them. A sender whose measurement exceeds the bound leaves the member out.
- Within the bound, a too large value dates only its own reading earlier,
  so it can only lower that reading's rank: it can keep a limited row latest
  against a reading sent at most an hour before the limit's observation,
  never longer, and it can never raise a reading above a limit (an evidence
  time is at most `observed_at_ms`, so a non-limited reading outranks a
  live limited row only when it was observed after it, as before AL57).
- A live limited row ignores the member, so no value of it can date a
  limit back below a reading it would otherwise outrank, or forward.

**Mixed versions.** The member is optional on every wire shape, and no
shape that carries it denies unknown members:

- a proxy or device before AL57 sends no `request_elapsed_ms`; a hub with
  AL57 orders those readings by `observed_at_ms`, as before, so the defect
  stays for that sender's readings until it is upgraded;
- a hub before AL57 ignores the member a newer sender sends and stores the
  reading without it, ordered as before;
- a device before AL57 pulling from a hub with AL57 ignores the member and
  merges its local copy by the old key, so its local latest row of a window
  may differ from the hub's while both hold such a pair. The hub's row is
  the one every surface reads from the hub, and that device's pushes carry
  its own observations only, which the hub merges by its own key.

Rows with `future_skew = 1` are not candidates. The AL0 draft compared
`reset_at` only when both rows had one, with a 120 s tolerance, and broke
ties within 1 s. Tolerances make that relation non-transitive: rows A, B
and C with resets at 0 s, 100 s and 200 s, observed in the order C, B, A,
give A over B and B over C (resets within 120 s, later observation wins)
but C over A (resets 200 s apart, later reset wins). So that draft could
not be order-independent.

Usage within one window instance is **not** assumed to be monotonic: rolling
windows can decrease. So the key compares times, never values. The same
rule, without the instance component, applies to `account_credential_facts`,
per `(account_id, device_id)`. Facts
are not merged across devices, because expiry is a per-device lineage
property. The dashboard shows the per-device rows, with the "this device"
row first.

**A reading without a 5-hour window (AL48).** The merge rule is per window. A reading that has
no 5-hour window writes no `rolling_5h` row, so the latest `rolling_5h` row stays as it was. A
partial reading therefore never reads as "no 5-hour limit". Only a 5-hour-limit marker row, written
by a reading that carries the verdict, says the limit is absent. Markers merge like every `other`
row: the newest observation wins. Whether the stored `rolling_5h` row is superseded is decided when
the rows are read, by comparing the marker's and the window's `observed_at_ms`
([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03), "The
served state, its precedence and its flips"). So the outcome does not depend on the order in which
observations arrive, as the rest of the rule does not.

**Offline.** A device that cannot reach its server:

- keeps collecting into its local store;
- shows its local latest windows, merged with the last server snapshot it
  pulled (rows observed elsewhere keep their `device_id` and their
  staleness);
- shows a banner "server unreachable since <time>".

On reconnect it pushes from `last_acked_local_seq + 1` and pulls since its
cursor. A device with no `sync-server` shows only local data and says so.

⚠ From AL40 the surfaces show this copy only as the
[local fallback](#the-local-fallback-copy): with the hub's name and the
copy's time, `view.origin` `local_fallback`, and only this device's own rows
once the copy is older than `fallback-max-age`.

**Sync status (AL16).** The daemon's list carries `sync_status`
(`AccountLimitsSyncStatus`: `state` `local`, `connecting`, `connected` or
`unreachable`; `server`, the catalog name; `last_sync_at_ms`;
`unreachable_since_ms`, the first failure in a row; `reason` from a fixed
vocabulary: `unreachable`, `refused`, `device_identity_required`,
`not_configured`, `local_store`, and with `connected` `hub_partial` (AL39: the hub
stores this device's windows but none of its facts, roster or status), never
response text). A server's list, the
CLI's offline reading and an older daemon's list omit it. The SSE stream
sends a `sync_status` event when the state, the server, the reason or the
outage start changes, and every 30 s while `connected`, so a client's "last
sync 12s ago" stays near the truth; a daemon with no `sync-server` sends
none (its `local` is in every list).

**Avoiding duplicate polling.** The scheduler computes due times from the
_merged_ windows (rule 5 of the adaptive interval). An account another
device observed recently is therefore not polled again. The recommended
setup enables `refresh-enabled` on one device per account: the one that
holds the account's browser profile, usually the workstation. Every device
records passively.

### Hub as the source of truth

> **Status:** ⚠ In progress. Operator decision of 2026-10-30 (approved;
> relayed by the subscription campaign's manager); milestones AL39-AL43. AL39
> (the push: facts, roster, device status, push on write, the hub's listing)
> and AL40 (the hub-view reader, the daemon's relay, the marked local
> fallback) are implemented, and so are the WebUI's and the Electron app's use
> of the view (AL41), the CLI's (AL42) and the TUI's (AL43). AL49 reads a hub
> whose catalog entry names it by several addresses ([As implemented
> (AL49)](#as-implemented-al49)). The `just` recipe legs and the live checks
> of AL39-AL43 and AL49 have not run yet.

Serves: AL-AREQ4, AL-AREQ5, AL-AREQ6.

Up to AL32 every collection point pushes its observations to the server,
and every display surface reads **its own device daemon**: the daemon's
store holds this device's rows merged with the rows it last pulled from the
server ([Multi-device synchronization](#multi-device-synchronization)). Two
surfaces on two devices can therefore show different values for the same
account at the same moment, each as current as its own last pull.

The decision changes the read side only:

- **Push (unchanged in direction).** Every collection point (each device
  daemon, each executor, the remote proxy) pushes its limit observations to
  the hub. AL39 completes what is pushed: credential facts, the registry's
  accounts and the device's collector state travel too, so the hub's view
  is not poorer than a daemon's.
- **Pull (new).** Every display surface (REST consumers, the WebUI, the
  Electron app, the CLI and the TUI) reads the fleet-wide view **from the
  hub**. The hub is the source of truth.
- **The local copy stays.** The device daemon keeps pulling the hub's rows
  into its store (AL16). That copy serves two readers: selection and the
  rate-limit wait-out (AL9), which must work offline and are not display
  surfaces, and the **local fallback** of every display surface when the
  hub cannot be reached (below).

**The trade-off.** A display surface now needs the hub to show the fleet
view: there is no purely offline fleet view, and every first read costs a
round trip to the hub instead of a read of the local database. The
mitigation is the [local fallback copy](#the-local-fallback-copy), which is
always marked as such and never presented as the hub's view.

#### The hub

The **hub** is the Agent Harbor server that a device's
`credentials.account-limits.sync-server` names from the user
configuration's `[servers.<name>]` catalog: an `ah server start`
deployment, the open server that runs the same `ah-rest-server` and
`ah-local-db` code as the daemon ([Assumptions](#assumptions)).
[Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) calls the same process "the
hub", and the glossary of [Docs-Site-PRD.md](Docs-Site-PRD.md) calls it the
"Central Hub".

Naming: earlier sections of this spec call it "the server", "the sync
server" and "the operator's self-hosted Agent Harbor server". They are all
the hub. "Server" stays where a sentence is about any `ah-rest-server`
(the daemon's or the hub's), and "the daemon" is always the device's own.

- **One hub per operator.** A device reads and writes the one hub its
  `sync-server` names. The CLI may name another catalog entry with
  `--hub <NAME>` for one run; it is always a catalog name, never a URL
  (AL16: only a catalog entry carries the hub's credential, and a URL would
  let a repository's configuration choose where the operator's account
  names go).
- **No hub.** A device whose `sync-server` is empty has no fleet view. Its
  surfaces show the local store, marked `local_only`, as today.
- **A hosted deployment is not a hub yet.** The real-hosted branch
  classifies the account-limit tables as unserved, and a hosted executor
  gateway stores no executor report
  ([issue](../issues/2026-10-26-a-hosted-executor-gateway-stores-no-executor-account-limit-reports.org)).
  A catalog entry that points at one answers the reads with `404` or `503`,
  which the readers treat as `unsupported` (see
  [Failure modes](#failure-modes)). Whether the hosted service becomes a
  hub is Open Question 16.

#### Push: every collection point to the hub

The paths of [Multi-device synchronization](#multi-device-synchronization)
stay as built. AL39 adds what a fleet view needs and today's push leaves
out.

| Collection point                             | Path (as built)                                                                                                   | Added by AL39                                                                          |
| -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- |
| Device daemon (workstation)                  | `POST /api/v1/account-limits/observations:batch` with its named per-client key and `X-AH-Device-Id` (AL16)        | `facts`, `roster` and `device_status` in the batch; a push on every local write        |
| Executor (enrolled)                          | `ReportAccountLimitObservations` on its SVID-authenticated QUIC connection, the REST batch as a JSON value (AL17) | `facts` in the batch; no roster (an executor holds no registry) and no `device_status` |
| Remote proxy (`serve-remote`)                | The batch route with a proxy service token, `account-limits:write` (AL17, sink (c))                               | Nothing: the proxy reports windows only                                                |
| Session proxies of a device (sinks (a), (b)) | Into the device's own store, then pushed by that device's daemon                                                  | Nothing                                                                                |

**Bindings (EWS10, approved by the operator on 2026-11-21).** The remote proxy's batch also carries,
optionally, the latest binding decision it recorded per account (the reason, and whether the weekly reset
ordering decided it), so the hub can show it. The batch grows one more optional member,
`bindings: [{account_id, reason, reset_ordering_decided, at_ms}]`, omitted when empty, accepted **only**
from a proxy credential (a batch from a device or any other sender that carries it is refused), with at
most one element per account: a batch naming one account twice is malformed and refused whole (`400`),
storing nothing (`AccountLimitObservationsBatch::repeated_binding_account`). A batch carries at most 500
bindings (`ACCOUNT_LIMIT_BINDINGS_MAX_BATCH`, as many as credential facts); a larger one is refused `400`
and stores nothing, so a proxy host with more sends them over several batches. A batch carrying bindings
from any sender but a proxy service token with `account-limits:write` (a device's named key, a session
token, an executor) is refused `403` and stores nothing, as a proxy's batch carrying `facts` is. The newest
`at_ms` wins against the row the hub already holds, so a replayed older record changes nothing, and a
record whose `at_ms` equals the stored one changes nothing either (the first stored stays, so a resent
batch never flips the row). `at_ms` is the proxy host's clock and is not corrected by the clock skew. The member is named
`bindings` in the acknowledgement's `accepted` once stored. The proxy host sends the records it wrote since
the hub last acknowledged them. It keeps what the hub acknowledged in memory only, so a restarted proxy host
sends every record of its `account-bindings.json` once more, which the newest-wins rule makes a no-op; a batch
the hub refuses for good settles the bindings it carried, as it drops the observations. The hub keeps one row per account (the latest only, no history) and holds no
account name beyond the account id it already holds. An older hub ignores the unknown member; an older
proxy sends none. Deploy order: hub, then proxy host, then WebUI. The plan is EWS10
(`milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`).

**What was missing before AL39.** § Batch payload said a batch element carries
"window or credential-facts fields". As built by AL16 and AL17 a batch carried
window observations only (`AccountLimitObservationsBatch.observations` and
`refreshed`, contract `crates/ah-rest-api-contract/src/account_limits.rs`),
so no device's credential expiry reached the hub. The hub also listed only
the accounts it held rows for, because it holds no credential registry: a
registry account with no reading yet ("no data yet") was not on the hub.
And the collector state, the in-flight refreshes and the refresh records
were kept per device and served by that device's daemon alone. The facts
gap was recorded as an issue (`2026-10-30-account-limit-sync-batches-carry-no-credential-facts`),
which AL39 closed.

**The batch grows three optional members** (all additive; each omitted when
empty):

- **`facts`**: the device's own `account_credential_facts` rows that the hub
  has not acknowledged, at most 500 per batch, in the shape of
  `AccountCredentialFacts` without `device_id` (the hub takes the device
  from the credential, as for windows). Facts are latest-per
  `(account_id, device_id)` and are not merged across devices (§ Merge
  rule), so the hub stores each as the device's latest row by the facts'
  merge key; a replay is a no-op. An executor sends the facts of the
  credentials it holds, stored under `executor:<executor id>`.
- **`roster`**: `{accounts: [{account_id, agent, name, created_at_ms?}]}`,
  the device daemon's registry accounts (names and agents only; never a
  credential), sent whole when it changed since the hub last acknowledged
  it and at least every 10 minutes. The hub keeps the latest roster per
  device and replaces it whole. A roster names at most 2000 accounts.
- **`device_status`**: `{collectors: [...], refreshing: [...],
last_refresh: [...]}`, this device's `collectors[]` rows, in-flight
  refreshes and refresh records (§ REST API, AL10, AL25, AL26) for the
  accounts it serves, sent when they change. The hub keeps the latest per
  device and does not keep history. A `refreshing` entry the device has not
  restated for 2 minutes is dropped, so a device that went away leaves no
  refresh "in flight" for ever.

The acknowledgement gains `accepted: ["facts", "roster", "device_status"]`,
the members the hub stored. A hub older than AL39 ignores unknown members
and names none, so the device keeps sending windows only and its sync
status says `hub_partial` (§ Failure modes).

**Push on write.** The AL16 worker runs a round every 5 s. From AL39 it is
also woken by every local write (debounced 250 ms), so a reading recorded on
a device reaches the hub in about one round trip, not up to 5 s later.
Under the display-from-the-hub model, this device's own readings appear on
its own dashboard only after the hub has them, which is why the push has to
be prompt. The 5 s round stays as the floor that retries and pulls.

**Which accounts the hub lists.** When at least one device has sent a
roster, the hub lists exactly the union of the devices' latest rosters (the
daemon's registry rule, § REST API, "Which accounts are listed", applied to
the fleet). An account no current roster names is not listed; its rows stay
stored. With no roster at all (every device older than AL39) the hub lists
every account it holds rows for, as today. `created_at_ms` is the earliest
any roster states. Whether an account removed on one device but still
registered on another should be listed is Open Question 19.

**Device-local fields gain a device.** `collectors[]` entries, `refreshing`
and `last_refresh` / `last_fallback` gain an optional `device_id` (additive;
a daemon fills its own). The hub serves every device's entries; a client
that predates the field reads the first entry as before.

**As implemented (AL39).** The contract is `AccountLimitObservationsBatch`'s
`facts` (`AccountCredentialFactsUpload`), `roster` (`AccountLimitsRoster`) and
`device_status` (`AccountLimitsDeviceStatus`), and the acknowledgement's
`accepted`; the executor's `AccountLimitObservationsReported` carries
`accepted` too. Where the text above left a choice open, it was made so:

- **A facts row names its account and its observation.** A batch member
  is not an element of an account, so each `facts` row carries `account_id`,
  and `observation_id`, which the facts' merge key compares (§ Merge rule);
  without it the hub could not tell a replay from a newer row of the same
  time. `observed_at_ms` is stored as sent: facts are compared only with
  facts of the same device, on that device's clock.
- **What each sender may push.** A credential bound to a device pushes every
  member; an executor's report `facts` only (a `roster` or `device_status`
  is `bad_request` and stores nothing); a proxy service token's batch, and a
  session token's (the daemon's own proxies, sink (b), which report windows
  only), carrying any member is `403` and stores nothing, its windows
  neither. Every member is validated before anything is stored, and the
  windows, the facts, the roster and the status are stored in one
  transaction (`AccountLimitStore::record_batch_with`).
- **The hub's tables** (migration `20261031000100_account_limit_hub_view`,
  both backends): `account_limit_device_rosters` and
  `account_limit_device_status`, the latest per `(org_id, device_id)` as JSON
  lists in the contract's shapes, each with the time the hub stored it. An
  empty roster is a device with no accounts, still a roster. Facts go to
  `account_credential_facts` under the credential's device.
- **The 2 minutes.** The hub serves a device's `refreshing` entries only
  while its status is at most 2 minutes old; a device restates its status
  every 30 s while a refresh runs, besides whenever it changes.
- **Which accounts.** A hub that also holds a registry of its own (the
  `ah server start` hub has the registry of its host) counts it as its own
  roster: with any roster stored, it lists the union of the rosters and its
  registry, and `created_at_ms` is the earliest any of them states. Without
  a roster it lists as before AL39: its registry's accounts when it holds
  one, else every account it holds rows for.
- **One `refreshing`, one `last_refresh` per account.** These fields hold
  one value, so the hub serves the newest any device stated (by
  `started_at_ms`, by `finished_at_ms`), with its `device_id`; a daemon
  that both refreshes and receives pushes keeps the newer of its own and the
  pushed one. `collectors[]` lists this server's own rows, with its device,
  then every pushed row.
- **The sender.** The AL16 worker (`account_limits::sync::SyncWorker`) sends
  the members after the windows of each round: this device's own facts that
  the hub has not acknowledged since the daemon started (a restart sends each
  once more, and the hub stores a replay once), in batches of at most 500;
  the roster (`DaemonMembers`, the registry's names and agents; none when
  the registry cannot be read, since an empty roster would drop the
  device's accounts from the list); and the status (its collector rows, and the
  scheduler's in-flight refreshes and records). A hub that names a carried
  member as not accepted gets the windows only, the status says `connected`
  with the reason `hub_partial`, and the members are offered again after
  10 minutes. The executor's worker has no `DaemonMembers`: it sends its
  windows and its facts.
- **Push on write.** The worker subscribes to its database's change
  notification (`Database::watch_account_limit_changes`: this process's
  writes at once, another process's within a second). A wake-up waits
  250 ms, coalesces the burst, and pushes without pulling; the round (5 s,
  or the backoff after a failure, during which wake-ups wait) still pulls.
  A push that finds nothing to send makes no request, so the worker's own
  cursor writes cost one quiet pass.
- **The stream** sends `device_status_updated` when a device's entries for
  an account change, one event per device naming the accounts.

#### Pull: every display surface from the hub

| Surface                                            | How it pulls the hub                                                                                                                   | Hub credential held by                                   |
| -------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------- |
| REST consumers of a device (agents, scripts)       | The daemon's `/api/v1/account-limits*` reads become a **read-through relay** to the hub (below); `?view=local` asks for the local copy | The daemon                                               |
| REST consumers of the hub                          | The hub's own routes, with a REST credential of the hub                                                                                | The consumer                                             |
| WebUI (`ah webui` on a device)                     | Unchanged client code: it reads the daemon, whose answer is the hub's view                                                             | The daemon                                               |
| WebUI served by the hub                            | Reads the hub's own store; `view.origin` is `hub`                                                                                      | -                                                        |
| Electron app                                       | The WebUI above, and its notifications read the daemon's (relayed) event stream                                                        | The daemon                                               |
| CLI (`ah account-limits`, `ah credentials status`) | Directly from the hub, through the hub-view reader                                                                                     | The CLI process (`server_access::resolve_server_access`) |
| TUI (`ah tui`)                                     | Directly from the hub, through the same reader                                                                                         | The TUI process                                          |

**One rule decides direct or relayed.** A Rust process that can resolve the
catalog entry's credential itself (the CLI, the TUI, the daemon) pulls the
hub directly. A surface that runs in a browser or an Electron renderer pulls
through the device daemon, because the hub's credential must never enter a
renderer ([Sensitive-Data-Sources.md § SDS5](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)):
a renderer holds only the daemon's GUI token or WebUI cookie, as today.

**The hub-view reader.** One Rust module, `ah_account_limits_hub` (a new
crate, so that the daemon, `ah-cli` and `ah-tui` share it without depending
on each other), implements the pull and the fallback once:

- `HubViewReader::list`, `account`, `history` and `events` read the hub's
  routes with the catalog credential, within `hub-timeout`;
- on a [failure](#failure-modes) they read the local copy instead (through a
  `LocalCopy` trait: the daemon's store in the daemon; the daemon's routes
  with `?view=local`, else the daemon database read-only, in the CLI and the
  TUI) and mark the answer;
- every answer carries the [`view`](#the-view-object) object, and no answer
  leaves the reader without one.

It is milestone AL33's hub source (handed to this campaign by the
subscription-model campaign) and the second implementation behind the two
client seams that campaign built: `credentials::status::DaemonConnection`,
which `ah credentials status` and `ah account-limits` share (AL34), and
`ah_tui::account_limits::AccountLimitsApi`, the TUI page's one `list()`
(AL35). AL42 and AL43 implement them over `HubViewReader`; neither seam names a
transport, so the verbs and the page change no rendering code to move.

**The daemon's relay.** While its `sync-server` names a hub, the daemon
answers `GET /account-limits`, `GET /account-limits/{account_id}`,
`GET /account-limits/{account_id}/history` and `GET /account-limits/events`
through its `HubViewReader`. Its rules:

- The caller authenticates to the daemon exactly as today (SDS5 data
  endpoint); the daemon calls the hub with **its own** catalog credential.
  The caller's credential is never forwarded, and the relay takes no target
  from the request: it reads only the hub the user configuration names, so
  it cannot be pointed elsewhere.
- The query parameters the route defines (`provider`, `agent`, `sort`,
  `changed_since`, the history range) are validated by the daemon and
  forwarded; `view=local` is handled by the daemon and never forwarded.
- The hub's answer is decoded into the contract types and re-encoded, never
  passed through as bytes, and is refused beyond 8 MiB. A field the
  contract does not have does not reach the caller.
- The refresh `POST`s stay the daemon's own: the scheduler runs on devices
  ([Refresh scheduler](#refresh-scheduler)); the hub has none and answers
  them `503`. A manual refresh is an action on this device, and its result
  reaches the display through the hub (below).
- A daemon without a `sync-server` serves its local store, marked
  `local_only`.

**What selection reads.** Selection, the wait-out and the scheduler's due
times keep reading the device's local store (AL9, § Refresh scheduler,
"Avoiding duplicate polling"). They are not display surfaces, they must not
wait on a network round trip, and they must work while the hub is away.

#### The hub's fleet view API

The hub serves the routes of [§ REST API](#rest-api) in the shapes defined
there. No new read route is added:

| Route on the hub                                  | What the fleet view adds                                                                                                                        |
| ------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/account-limits`                      | Every device's windows merged (§ Merge rule), every device's facts, the roster union, every device's `device_status`, and `view`                |
| `GET /api/v1/account-limits/{account_id}`         | The same for one account, with `view`                                                                                                           |
| `GET /api/v1/account-limits/{account_id}/history` | Every device's stored history of the window (the hub keeps every pushed observation, pruned to the AL18 tiers), with `view`                     |
| `GET /api/v1/account-limits/events`               | SSE as on the daemon, with `view` events; `window_updated` and `credentials_updated` for every device's writes; `device_status_updated` (below) |
| `POST /api/v1/account-limits/observations:batch`  | The `facts`, `roster` and `device_status` members (above)                                                                                       |
| `GET /api/v1/account-limits/sync/windows`         | Unchanged: what a device pulls into its local copy (AL16)                                                                                       |

`device_status_updated` (`{device_id, accounts: [account_id], now_ms}`)
tells a client that a device's collector state, in-flight refreshes or
refresh records changed; the client re-reads those accounts, or applies the
`refreshing` marks it carries (`refresh_started` and `refresh_finished` stay
events of the daemon that ran the refresh).

##### The `view` object

Every list, one-account answer, history answer and SSE `snapshot` carries
`view`, and the stream sends a `view` event whenever it changes:

| Field                      | Meaning                                                                                                                                                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `origin`                   | `hub` (the hub's answer), `local_fallback` (the hub was configured and could not be read), `local` (the caller asked for the local copy), `local_only` (no hub configured)                                                |
| `hub`                      | The hub's catalog name, when one is configured (never its URL)                                                                                                                                                            |
| `as_of_ms`                 | `hub`: the hub's `now_ms`. Otherwise the last time the local copy merged the hub's rows (`last_sync_at_ms`), or `null` when it never has                                                                                  |
| `hub_unreachable_since_ms` | `local_fallback`: the first failure of the current outage                                                                                                                                                                 |
| `reason`                   | From a fixed vocabulary, never response text: `unreachable`, `timeout`, `refused`, `unavailable`, `unsupported`, `forced_local`, `not_configured`; from AL49 also `all_addresses_unreachable` and `all_addresses_timeout` |
| `scope`                    | `fleet` (the merged copy) or `own_device` (only this device's rows: the copy is older than `fallback-max-age`)                                                                                                            |

The hub itself serves `{origin: "hub", as_of_ms}`; the reader adds `hub`.
`view` replaces nothing: `sync_status` (AL16) still says whether **this
device's own readings** reach the hub, which a hub view cannot show (see
"The hub answers, but this device's push fails" below). A client of a
daemon older than AL40 receives no `view` and treats the answer as `local`.

#### Real-time updates

- **The hub's stream.** `GET /api/v1/account-limits/events` on the hub is
  the same route as on the daemon; its change detection works on both
  backends (§ REST API, "Change detection for SSE"), so a pushed batch
  reaches every subscriber within about a second of its commit.
- **The relay.** The daemon keeps one upstream subscription to the hub
  while at least one local subscriber is connected, however many there
  are, and fans its events out. It adds its own action events
  (`refresh_started`, `refresh_finished`, `refresh_recorded`, and the new
  `refresh_pushed` below), which belong to this device.
- **Direct readers.** The CLI's `--watch` and the TUI subscribe to the
  hub's stream themselves.
- **A refresh's result.** After a manual refresh, the daemon wakes its sync
  worker, and sends `refresh_pushed` (`{refresh_id, account_id, acked,
now_ms}`) once the hub has acknowledged the refresh's rows (`acked:
true`), or once the push failed (`false`). The new reading then arrives
  as the hub's `window_updated`. `ah credentials status --refresh` waits for
  `refresh_pushed` before it reads the hub, bounded by its timeout.
- **Expected latency.** A reading recorded on any collection point reaches
  every connected surface in about the push round trip, plus up to a second
  of the hub's change detection, plus the relay's hop: about 2 s on a LAN or
  tailnet. The 5 s floor of the push round bounds it at about 7 s when the
  write-triggered push is missed. Today a reading of another device takes
  up to two 5 s rounds (its push, then this device's pull).

#### The local fallback copy

The fallback is the device daemon's own store: this device's rows, merged
with the rows the AL16 pull last brought from the hub.

- **When it is used.** Only when the hub is configured and its read
  [fails](#failure-modes): it cannot be reached, it does not answer within
  `hub-timeout` (default 3 s), it refuses the credential, it answers `5xx`,
  or it does not serve the routes. Never because the hub's answer is
  unwelcome: a hub's `404` for one account is the answer, not a reason to
  fall back. And on request: `--local` on the CLI, `?view=local` on REST.
- **How it is marked.** `view.origin` is `local_fallback` (or `local`), on
  every answer and in the stream. Every surface shows a line that cannot be
  mistaken for the hub's view, naming the hub and the copy's time:
  - WebUI and Electron: a warning banner above the table, "Hub hub-a
    unreachable since 13:02; showing this device's local copy as of 12:58";
  - CLI: the same line on stderr, and exit status 3 (below);
  - TUI: the same line in the page's header, in the warning style and with
    the words, never by color alone.
- **Its staleness bound.** `fallback-max-age` (default 24 h). While the
  copy's last merge with the hub is younger, the fallback is the merged
  fleet copy (`scope: fleet`), and each row keeps its own `device_id` and
  freshness. When it is older, or the copy never merged the hub's rows, the
  fallback shows **only this device's own rows** (`scope: own_device`),
  which are current, and the line says so: "Hub hub-a unreachable since
  Tuesday 13:02; showing this device's own readings only (the fleet copy
  is older than 24 h)"; the WebUI, which does not read the bound, names the
  copy's time instead ([As implemented (AL41)](#as-implemented-al41)). Other
  devices' readings that old would mislead more than they inform (AL-AREQ3).
- **What it lacks.** The copy holds other devices' windows only (the AL16
  pull carries windows), so in the fallback other devices' credential
  facts, collector state and refreshes are absent; this device's are
  present. The surfaces do not invent them.
- **Never presented as the hub's view.** The reader sets `view` before an
  answer leaves it, the relay never re-labels it, and the surfaces render
  the line for every origin but `hub`. A JSON consumer reads
  `view.origin`. The tests assert that no fallback answer, frame or CLI
  output lacks the mark.
- **Recovery.** After a failure the reader re-tries the hub in the
  background (1 s, 2 s, 4 s, … up to 30 s, as AL16's worker) and serves the
  fallback at once in the meantime, so only the first read after a failure
  waits for the timeout. When the hub answers again, a stream sends a `view`
  event and a fresh `snapshot` from the hub.

#### Failure modes

| Situation                                                                                  | `view` and what the surface does                                                                                                                                                     |
| ------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Hub not reachable (connect refused, no route, DNS)                                         | `local_fallback`, `unreachable`                                                                                                                                                      |
| A hub named by several addresses (AL49): every address refused within `hub-timeout`        | `local_fallback`, `all_addresses_unreachable`: "Hub hub-a unreachable at every address since 13:02; …"                                                                               |
| A hub named by several addresses (AL49): `hub-timeout` ran out before any address answered | `local_fallback`, `all_addresses_timeout`: "Hub hub-a not answering at any address since 13:02; …"                                                                                   |
| A hub named by several addresses (AL49): one address fails, another answers                | `hub`: the answer is the hub's, whichever address served it; no line, no banner                                                                                                      |
| No answer within `hub-timeout`; stream silent for 45 s (three keep-alives)                 | `local_fallback`, `timeout`                                                                                                                                                          |
| Hub refuses the credential (`401`, `403`)                                                  | `local_fallback`, `refused`; the line names the catalog entry and `ah login`, never the response text                                                                                |
| Hub `5xx`                                                                                  | `local_fallback`, `unavailable`                                                                                                                                                      |
| The catalog entry does not serve the account-limit routes (`404` on the list, `503`)       | `local_fallback`, `unsupported` (a hosted deployment today)                                                                                                                          |
| No hub configured                                                                          | `local_only`, `not_configured`: "This device's data only (no hub configured)"                                                                                                        |
| The hub answers, but this device's push fails                                              | `hub`, with `sync_status` `unreachable` or `refused`: "This device's readings have not reached hub hub-a since 13:02". The hub's view is shown as it is; local rows are not overlaid |
| The hub predates AL39 (ack names no `accepted` member)                                     | `hub`; `sync_status.reason` `hub_partial`: "Hub hub-a does not store credential expiry or refresh state; update it"                                                                  |
| The daemon is not running (CLI, TUI)                                                       | No effect on the hub read. The fallback reads the daemon database read-only                                                                                                          |
| Neither the hub nor a local copy can be read                                               | The surface says so; the CLI exits 4                                                                                                                                                 |

#### As implemented (AL40)

The reader is `crates/ah-account-limits-hub` (`HubViewReader`, `LocalCopy`,
the `HubTransport` it reads the hub through, and `RestHubTransport` over
`ah_rest_client` with the caller's catalog credential, renewed after a `401`
like every REST call); the daemon's relay is
`ah_rest_server::account_limits::relay` (`HubRelaySetup`, which `ah-cli`'s
daemon runtime installs in every device daemon, and `DaemonLocalCopy`, the
daemon's store rendered by its own list, account and history readers); the
contract is `AccountLimitsView` (with the `view_origin`, `view_reason` and
`view_scope` vocabularies), `AccountLimitsViewQuery` (`?view=`) and
`AccountLimitsRefreshPushed`. Where the text above left a choice open, it was
made so:

- **Unmarked by construction.** The reader's answers are `Viewed` values,
  whose only constructor sets the view in the value too, and its stream's
  snapshots are `Viewed` lists; no reader path returns a bare answer.
- **Who relays.** A device daemon relays (the runtime gives it a
  `HubRelaySetup`); a server without one is the hub and marks its own
  answers `{origin: hub, as_of_ms: now_ms}`. A device daemon without a
  `sync-server` answers `local_only` (`reason: not_configured`); its other
  organizations, which no hub view covers, likewise.
- **The view of each origin.** `hub`: `as_of_ms` and, from the reader, the
  `hub` name; no `reason` or `scope`. `local_only`: no `hub`, no `scope`. `local`
  (`?view=local`): `reason: forced_local`, the hub's name when one is
  configured, and `scope: fleet` (`fallback-max-age` bounds the fallback, not
  a copy asked for). `local_fallback`: as in [The `view`
  object](#the-view-object). A configured `sync-server` that names no catalog
  entry, or whose entry gives no usable client, is `local_fallback` with
  `reason: refused` (the line names the entry and `ah login`). `as_of_ms` is
  the sync worker's last successful exchange with the hub (`sync_status`'s
  `last_sync_at_ms`, a push or a pull), and after a restart, until the first
  one, the sync cursor's last contact.
- **Statuses.** A `2xx` that does not decode as the contract is
  `unsupported`, as is any `4xx` but `401`/`403` (`refused`). A `404` of the
  one-account or history route is passed on only when its problem document's
  `detail` is `no such account` (`ACCOUNT_LIMITS_NO_SUCH_ACCOUNT`, which every
  server's routes answer); any other `404` means the routes are not served.
  The history route's `400` is passed on; the daemon validates the history
  query itself first, so it is rare.
- **No caller makes the hub fail.** A request the hub could not answer as
  asked is the caller's error, refused before the hub is asked, so it starts
  no outage: an account id that is empty, `.` or `..` (whose encoded segment,
  `%2E%2E`, a URL resolves as `..`, onto another route) is `404`, and a path
  and query longer than 4 KiB is `400`. Independently, the REST client's
  `get_response` refuses a path with a dot segment, literal or encoded, or one
  that leaves the base URL's origin or path, before anything is sent.
- **What the relay drops.** The hub's own `sync_status`, and on its stream
  its `sync_status` and `refresh_*` events (they describe the hub's device,
  and the daemon adds its own), and any event the contract does not know.
- **One upstream stream per distinct query**, not per daemon: the query's
  filters and order shape the hub's snapshot. A subscriber joining a
  running upstream gets a fresh snapshot from a list read (during an outage,
  the copy's, at once); one that falls 256 frames behind gets a fresh
  snapshot instead of the frames it missed. The upstream closes with its
  last subscriber. The queries come from the daemon's callers, so a daemon
  keeps at most 32 distinct upstreams open; a subscriber with another query
  is refused `429`. Each subscriber keeps the view it was last told: its first
  snapshot comes from a list read and can differ from the upstream's (the
  hub failed in between), so a snapshot of another view is preceded by a
  `view`, and a `view` it already holds is not repeated.
- **The outage's probe is light.** The background re-probe (1 s doubling to
  30 s) asks `GET /api/v1/account-limits/sync/windows?changed_since=<the
largest i64>`, the AL16 pull of the windows changed after the end of time,
  never the list. It passes the same data credential and `account-limits`
  grant as the list, so an answer still proves the reader may read, and the
  hub answers it with one store query that matches no row. An outage is
  often a slow hub, and a full list read per probe from every daemon
  (about 0.4 a second on 2026-12-01, each abandoned after `hub-timeout`)
  added to the queue that made it slow (OBS-M16's hub volume review). A
  `2xx` ends the outage without its body being read; a `404` (a hub that
  predates AL16) is probed with one list read instead; anything else keeps
  the outage and backs off. A read that succeeds also ends it.
- **A stream follows every read.** A stream still reading the hub turns to
  the fallback when any read of the same reader starts an outage, not only
  when its own connection fails: a hub that went away can leave the
  connection open and silent until the 45 s silence bound.
- **The fallback stream** re-reads the local copy after each burst of writes
  to it (250 ms), since the copy's rows are re-rendered rather than diffed,
  and sends a fresh `snapshot` when what it lists changed (the sync worker's
  own cursor write after each round changes nothing it shows); while it
  serves the copy it asks the configuration again every 10 s. A daemon's
  stream for `local` and `local_only` is its own granular feed
  (`window_updated` and the rest), with the view on its snapshot.
- **`refresh_pushed`.** Sent for a manual refresh's accounts (an unattended
  refresh names its trigger and gets none) by a daemon whose sync worker runs
  with a hub configured; the push it waits for runs at once, during a backoff
  too. The hand-over subscribes to the refresh events before the worker is
  set up and asks the push itself whether a hub is configured, so a refresh
  that ends before the worker's first exchange (the one a command that starts
  the daemon asks for) gets its event too. A push that finds nothing pending
  is `acked: true`: what it would have sent is acknowledged already. Without
  an answer within 60 s it is `acked: false`.
- **`ah credentials status --refresh` until AL42.** The command still reads
  the daemon, which relays the hub. So that it does not regress, it refreshes
  the accounts of the daemon's own copy (`?view=local`: this device's, the
  ones its scheduler can refresh; the hub's view also lists other devices'),
  and while the daemon's stream serves the hub's view it waits, after each
  `refresh_finished`, for that refresh's `refresh_pushed` (at most 15 s, and
  never past `--timeout-seconds`) before it reads the list, so the printed
  view holds the refreshed reading.
- **Settings.** `hub-timeout` is 1 s to 60 s, `fallback-max-age` at least
  1 s; an invalid value is refused naming the key (the reader then uses the
  defaults, and the scheduler, which reads the same table, reports
  `settings_invalid`). The daemon resolves the hub and the settings at most
  once a second for its reads, with the sync worker's resolver, so both
  present the same credential.
- **`?view=`** other than `local` is refused `400`.

#### As implemented (AL49)

A hub's `[servers.<name>]` entry may name it by `url` and an ordered
`fallback_urls` list ([Self-Hosted-Fleet.md §3.10](Self-Hosted-Fleet.md#310-server-address-resolution-and-fallback)).
From AL49 every reader of the hub walks those addresses with the
resolver of `ah-config-types` (`AddressSelector`, `AddressRun`): the hub-view
reader's list, one-account, history and stream reads, so the daemon's relay,
the CLI and the TUI; and the AL16 sync worker's pushes and pulls. The pieces
are `ah_account_limits_hub::HubAddresses` (one entry's client and selector),
`RestHubTransport` over it, `RestClient::with_alternate_bases`,
`get_response_via` and `send_with_headers_via` in `ah-rest-client`, and
`ServerAccess::fallback_urls` in `ah-cli`. Where §3.10 and the text above
left a choice open, it was made so:

- **One selector per resolved entry.** The client, its credential (and its
  renewal) and the selector belong to the entry, not to a request: every read
  of a reader shares them, and the daemon's resolver keeps them while the
  entry's name and addresses stay the same. The relay and the sync worker each
  resolve the entry, so each keeps its own selector. A run works on a copy of
  the selector and writes it back when it ends; of two concurrent runs the
  later one's observation stands.
- **The reader's deadline drives the resolver.** Each read computes one
  deadline, `hub-timeout` (default 3 s) from its start, and passes it to the
  transport. The resolver walks the addresses under it. Its per-address cap
  bounds **connection establishment** at one address (name resolution, TCP,
  TLS: the client's connect timeout), the smaller of the cap and the remaining
  deadline. Once an address has accepted the connection and the request is
  sent, that attempt owns the rest of the deadline: every address names the
  same hub, so a hub slow to answer (a large list, a slow link) is the hub
  being slow, and moving on would turn a slow answer into a failover or an
  outage. §3.10 lists connection refused, connect timeout and TLS failure as
  the failures that move on, and the cap is applied to exactly those. The
  answer's body is due by the same deadline. The reader's own bound is 250 ms past the
  deadline and only catches a transport that does not keep it. The cap and the
  re-probe interval are the resolver's defaults; no account-limits code sets
  them, so the operator's answers to OQ-SF1 and OQ-SF2 change `ah-config-types`
  alone. **Decided (operator, 2026-11-04):** OQ-SF1 60 s and OQ-SF2 1000 ms,
  applied to connection establishment only
  ([Self-Hosted-Fleet.md §3.10](Self-Hosted-Fleet.md#oq-sf1)). Both are the
  defaults AL49 already takes, and the connect-only reading is the one
  described here, so nothing changes. The cap applies to multi-address
  entries only (see "Known limits" below).
- **What moves on.** A transport failure (connection refused, connect
  timeout, TLS, a connection broken before the answer) and a `421` move on to
  the next address. An attempt that runs into the deadline ends the walk
  (`all_addresses_timeout`), and its address is reported to the resolver as
  failed, so the next walk, the outage's probe included, starts at `url`. Every other status is the hub's answer and is mapped as
  in [As implemented (AL40)](#as-implemented-al40): a `401` or `403` is
  `refused`, a `5xx` `unavailable`, and none of them is retried at another
  address.
- **The resolver alone chooses the address; the reader declares the outage.**
  A fallback that answers is the hub answering: `view.origin` is `hub`, under
  the catalog name, and no surface shows a line or a banner for it. The
  reader's outage starts only when a walk as a whole fails
  (`all_addresses_unreachable`, `all_addresses_timeout`), or when an address
  answers with a failure (the AL40 reasons). The outage's background probe
  (1 s doubling to 30 s) is one more walk; the resolver has no backoff of its
  own, only its order, so the two never back off twice. During an outage the
  sticky address has failed, so the resolver's order is back at `url` and
  every probe walks from it. While a fallback serves, the resolver's re-probe
  (60 s, OQ-SF1) makes the next request try `url` first. That costs a read at
  most one cap while `url` stays down, and it is not an outage.
- **The new reasons and their words.** `view.reason` gains two values,
  additive (a client that predates them reads "could not be read"). An entry
  with one address keeps the AL40 reasons (`unreachable`, `timeout`).

  | Reason                      | When                                                                       | WebUI and Electron banner, TUI header line, CLI stderr line                                        |
  | --------------------------- | -------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
  | `all_addresses_unreachable` | Every address of the entry refused (or answered `421`) within the deadline | "Hub hub-a unreachable at every address since 13:02; showing this device's local copy as of 12:58" |
  | `all_addresses_timeout`     | The deadline ran out before any address answered                           | "Hub hub-a not answering at any address since 13:02; showing this device's local copy as of 12:58" |

  An address that sent its headers and then stalls is the hub being slow,
  not an address that cannot be reached: `timeout`, as for one address. The
  CLI's exit status and `--no-fallback` line are unchanged: "Hub hub-a could not
  be read (unreachable at every address); …".

- **Streams.** The stream's open is one walk: connecting up to the response
  headers within the deadline, then the first snapshot within the same
  deadline, the reader's own wait (a hub slow to send it is `timeout`). After
  that the stream has no deadline, and the resolver never closes it: the
  45 s silence rule is the only bound. When the open stream's connection breaks
  or ends, its address is reported to the resolver as failed, as a refusal in
  a run would be. The reconnect after the outage's probe therefore walks from
  `url` again under a fresh deadline, and never tries the dead address first.
- **The view names the catalog entry.** `view.hub` is the catalog name, never
  an address or a host name. The reader's outage identity is the catalog name
  with every address (`ServerAccess::identity`), so an edited entry starts
  afresh; it is never shown. The resolver's log lines are at debug level and
  name an address by its position (`0` is `url`). An error from resolving the
  entry, which may quote an address, is logged at debug, and the warning names
  the catalog entry only.
- **Origin confinement by set.** The entry's client knows its validated
  origins. `get_response_via` and `send_with_headers_via` accept only one of
  them, refuse every other origin before anything is sent, and confine the
  path at that origin exactly as `get_response` confines it at the base URL
  (no dot segment; nothing above the base path; an absolute URL naming another
  server refused). An alternate takes the base URL's own path, so a request
  resolves to the same route at every address. The credential is the entry's,
  presented at whichever address answers; the caller's is never forwarded, and
  the relay still takes no target from its caller.
- **Validation.** The catalog loader does not validate an entry (recorded as
  an issue: `issues/2026-11-03-the-servers-catalog-loader-does-not-validate-fallback-urls.org`).
  Resolving the entry for these readers refuses `fallback_urls` whose scheme,
  port or path differs from `url`'s: the hub is then unusable, `refused`, and
  the line says to check its `[servers.<name>]` entry. The client checks the
  addresses again when it is built.
- **The AL16 sync worker.** Its pushes and pulls target the same hub, so they
  walk the same addresses under each request's 30 s bound: connecting is
  bounded by the cap, an address that accepted the connection has the rest of
  the 30 s to answer (a batch the hub stores before it acknowledges may take
  longer than the cap), the body is read within what is left, and a transport
  failure or a `421` moves on. A refusal (`401`,
  `403`, a device-identity `409`) is the hub's answer. No address answering is
  `unreachable` in `sync_status`, the AL16 vocabulary, unchanged. A batch is
  idempotent on the hub (a replay of a `local_seq` is a no-op), so a batch
  retried at another address is stored once.
- **Unchanged.** The 8 MiB answer bound, the relay's 32 distinct upstream
  streams, the silence rule, `fallback-max-age` and the reader's outage
  backoff.
- **Known limits.**
  - The cap bounds connecting only (decided in the AL49 review, 2026-11-03).
    An address that accepts the connection and then never answers (a
    forwarder in front of a hub that is gone, a pooled keep-alive connection
    whose route died silently, as when a laptop leaves the network) holds the
    read until `hub-timeout` runs out: that read is `all_addresses_timeout`,
    and the next walk starts at `url`, so the outage's first probe (1 s later)
    reaches the other addresses. A cap on the whole attempt would move on
    sooner in that case, but it fails every request a healthy hub answers
    more slowly than the cap, on every address, which turns a slow hub into an
    outage and a slow batch acknowledgement into `unreachable`. This is input
    for OQ-SF2, which the operator decided on 2026-11-04 as the cap on
    connection establishment only. A single-address entry keeps the connect
    bound it had before AL49 (5 s, within the deadline). Self-Hosted-Fleet
    §3.10 scopes the cap to multi-address entries. Decided (operator,
    2026-11-04): a single-address entry keeps its 5 s connect timeout, which
    is what AL49 built, so no code changes.
  - A stored `ah login` session is renewed at the server it was issued by,
    the entry's `url`. While `url` is down, an expired session cannot be
    renewed and the reader reports `refused`. The catalog entry's API key,
    which the device daemons use, needs no renewal.

#### Dead accounts (AL55, planned)

☐ Planned. Serves: AL-AREQ16, AL-AREQ1, AL-AREQ5. Milestone AL55 (operator,
2026-11-04). On 2026-11-05 the operator scoped AL55 to the **device side**:
the dashboard hides retired, expired and signed-out accounts by default,
in a collapsed group with a filter, and entries that no device holds stay
listed. The hub side is
[AL55-hub](#al55-hub-accounts-without-a-usable-credential), Proposed, owner hub-auth, code
waiting on spec approval. Its rework of 2026-11-21 (the operator's steer:
the vault decides which accounts exist, and an account without a usable
credential is alerted, not hidden) conflicts with this section's
`expired` and `signed_out` rule; the conflict is stated there for the
operator.

**How dead entries reach the listing today.** A hub lists the union of
every device's latest roster (`AccountLimitStore::roster_union` in
`crates/ah-local-db/src/account_limits.rs`, read by `read_accounts_from` in
`crates/ah-rest-server/src/handlers/account_limits.rs`). Open Question 19
decided it with no age bound, so a device that is never seen again (a test
harness that pushed to the operator's hub, a reinstalled workstation with a
new device id) keeps its roster's accounts listed forever. The device's
`ah credentials remove` and `retire` act on that device's registry, so no
credential verb run elsewhere reaches such an entry. A live device's roster
also lists every registry account whatever its status
(`DaemonMembers::roster` in `crates/ah-rest-server/src/account_limits/sync.rs`
sends `account_id`, `agent`, `name` and `created_at_ms`, not `AccountStatus`).
So a `Retired` copy (`crates/ah-credentials/src/types.rs`: "the copy of a
login that another device now holds") and a login whose refresh token
lapsed stay in the main table with the live accounts.

**Which list a surface shows.** With a hub configured, every display
surface shows the hub's fleet view: `ah account-limits`,
`ah credentials status` and the TUI read the hub directly
(`crates/ah-cli/src/credentials/hub_view.rs`, AL42 and AL43), and the WebUI
reads it through its daemon's relay (AL40, AL41). A device's own list is
shown only with no hub configured, under `--local` (`?view=local`), or as
the marked local fallback copy.

**What a surface can read today.**

| Fact            | A device's own list                                                                                                                                                                                              | The hub's fleet view                                                                                                                                         |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| signed out      | `credentials[].signed_in` (`signed_out`, `invalid`; § `account_credential_facts`)                                                                                                                                | the same, one entry per device that pushed facts, gone devices included                                                                                      |
| expired         | the facts' re-login expiry columns; the device writes a lapsed one as `signed_out` (AL6's rule)                                                                                                                  | the same columns; a gone device's stored facts are never derived again, so only the columns show that its login has since lapsed                             |
| registry status | not served: `registry_accounts` reads the registry but serves no status. Only `vault_credentials[].local_copy` (`retired`, for a retired copy with a holder record) hints at it, and no surface reads that field | not served: the roster carries no status (`DaemonMembers::roster`) and `roster_union` keeps none, so a retired copy is indistinguishable from a live account |
| holders         | the device itself                                                                                                                                                                                                | not served: `roster_union` keeps no device per account; `account_limit_device_rosters.received_at_ms` holds each device's last roster time                   |

**Served (additive, AL55).** A device's own list gains `registry_status` on
each account: the registry's `AccountStatus` (`active`, `inactive`,
`expired`, `error`, `retired`), filled by `registry_accounts`. A server that
has received device rosters (a hub) leaves the field out, because its
union does not know each device's status. An older server sends no field,
and a surface then classifies no account `retired`. Nothing else is added
to the wire.

**Dead, in AL55.** Each surface classifies, at its clock, with one pure
function in Rust and TypeScript, as it reads the pace:
`ah_account_limits::dead_reasons(account, now_ms)` (the TUI and the CLI)
and the view model's `deadReasonsOf` (the WebUI), asserted against shared
vectors (`crates/ah-account-limits/tests/fixtures/dead/vectors.json`). An
account is dead when one of these holds (reasons in this order):

1. `retired`. Its served `registry_status` is `retired`. It is dead at once,
   with no grace (Open Question 30, open): this copy is
   kept only until `ah credentials remove`, and the login is used on the
   device that holds it.
2. `expired` or `signed_out`. Every entry of `credentials[]` is signed out:
   its `signed_in` is `signed_out` or `invalid`, or its re-login expiry
   (AL6's: refresh, else issued token, else session, else access without
   refresh) has passed at the surface's clock. It has been so for
   `dead-after`, 7 days (Open Question 30, open): the
   newest of its window observations, its passed re-login expiries and its
   `created_at_ms` is more than 7 days old. The reason is `expired` when
   every entry's expiry has passed, and `signed_out` otherwise. The grace
   keeps a login that has just lapsed in the main table, where AL30's
   "Re-authenticate" note asks the operator to act.

An account with no `credentials[]` entry is never dead by rule 2. Nothing
is stored: a fresh sign-in writes facts that read `signed_in`, so the
account is live again at the next read, at once. `dead-after` is a
constant in AL55, shared by the vectors, because the WebUI reads no
configuration. It becomes the setting
`credentials.account-limits.dead-after` with AL55-hub, when the server
classifies.

**What AL55 can and cannot classify on the hub's view.** Without AL55-hub,
the fleet view carries the facts and the windows but no registry status and
no holders:

- _It can_ classify `expired` and `signed_out`. "Every entry of
  `credentials[]`" there means every device the hub has facts from, gone
  devices included, not every live holder. An entry left by a gone device
  whose last facts read signed out, or whose re-login expiry has since
  passed, is classified dead after 7 days with no reading, and this covers
  the operator's expired or signed-out test entries. A gone device whose
  last facts read signed in, with no stated expiry, keeps the account live:
  the error is a miss, never a live account shown as dead.
- _It cannot_ classify `retired` there. The hub serves no status, and the
  relaying daemon does not overlay its own registry's: its copy being
  retired means another device holds the login, so it says nothing about
  the account across the fleet. A retired copy stays listed, as today.
- _It cannot_ classify an entry that no device holds (`no_live_holder`),
  nor one whose only facts came from a gone device that read signed in.
  Those stay listed, as today, until AL55-hub.
- _It cannot_ forget anything.

On a device's own list (no hub configured, `--local`, the fallback copy)
AL55 classifies all three reasons.

**The default view** (Open Question 29, open). Dead
accounts leave the main table and its orders. They are counted in one
collapsed group at the end of the table, under the same column headers:
"Dead accounts (3)", with a disclosure control (`aria-expanded`). Opened,
it lists them in alphabetical order, each with its reason in words
("retired", "signed out, no reading since Oct 30", "login expired Oct 28").
The state filter gains "Dead". The filter "All" shows the group collapsed,
and a toolbar toggle "Show dead accounts" (kept in `localStorage`) opens it.
Dead accounts never count toward "Available now" or any order, and AL53
does not refresh them on view. The group is absent when no account is
dead.

- **TUI.** The same group is a last line, `▸ 3 dead accounts (d)`. `d`
  toggles it, and the choice is kept in `tui-state.toml`.
- **`ah account-limits` and `ah credentials status`.** Dead accounts are left
  out of the table. A one-line footer counts them:
  `3 dead accounts not shown; --dead to list them`. `--dead` lists only
  them, with a REASON column, and `--all` lists everything. `--json` is
  unchanged: it carries every account as served, dead or not, and the
  classification, like the pace and the severity, is each client's reading.

**Open Question 19 stands.** AL55 does not put an age bound on the roster
union, which stays as decided. Every roster still counts. What changes is
the display.

#### AL55-hub: accounts without a usable credential

☐ Proposed: an agent's draft, not approved; it awaits the operator's
approval. Owner: hub-auth (assigned by the operator 2026-11-08). Serves:
AL-AREQ16, read with the operator's steer of 2026-11-21 below. No hub code
is written until this spec is approved. Its open questions are 33 to 37;
the forget and tombstone design this section held until 2026-11-21, and
with it Open Questions 31 and 32, is withdrawn.

**The operator's steer (2026-11-21), verbatim.** "The knowledge for what
accounts exist is managed centrally in the vault. Accounts are associated
with reusable or rotated credentials. An account can go without
credentials, but this does not remove the knowledge of an account. The
system is typically configured with hard login credentials that can be used
to mint rotatable credentials, so our goal is to never allow an account to
go without usable credentials. If this happens, it is a highly alertable
state that the operator should be notified about to remedy -- through the
level-triggered notification support in the inbox."

**Terms.**

- **Account.** An entry of the vault registry (`acct/<name>/<agent>`,
  [VAR-AREQ1](Credentials-Management.md#var-areq1-every-account-the-fleet-uses-is-managed-and-observed-in-the-vault)).
  The vault is the only source of which accounts exist. An account exists
  until the operator removes it from the vault (`ah credentials remove`,
  from any enrolled device). Nothing else ends it: not losing every
  credential, not a device that stops reporting, not time.
- **Retired account.** An account the operator retired
  ([Vault-Account-Registry.md](Vault-Account-Registry.md), Q68). It still
  exists. Retiring is the operator's statement that it is not to be used,
  so it raises no alert.
- **Credential.** A secret minted in an account
  ([Vault-Account-Credentials.md](Vault-Account-Credentials.md), Q81-Q92):
  _reusable_ (an API key or a setup token, several devices at once) or
  _rotatable_ (a rotating token family with one holder; the members of the
  account's pool,
  [VAR-AREQ3](Credentials-Management.md#var-areq3-an-accounts-pool-of-credentials-decides-which-accounts-are-admissible)).
- **Usable credential.** A credential that can authenticate a request now:
  not retired, not signed out or invalid, its re-login expiry (AL6's rule)
  not passed, and, for a rotatable one, its holder able to use it (Open
  Question 35). A credential held at its usage limit is still usable:
  limits are per account (Q86) and are what the rest of this document
  shows; they say nothing about credentials.
- **Hard factor.** A long-lived sign-in factor stored in the vault that
  lets Agent Harbor sign in unattended and mint a new rotatable credential:
  an imported passkey
  ([Passkey-Credential-Importer.md](Passkey-Credential-Importer.md)), a
  TOTP seed or the AH-managed soft passkey
  ([Hard-Credential-Enrollment-and-Transfer.md § 1.1](Hard-Credential-Enrollment-and-Transfer.md#11-principle-warm-soft-credentials-first-optional-hard-credentials-for-unattended-renewal)).
  It mints only where the account's policy allows an unattended sign-in
  (`LoginAutonomy::StoredFactors`) and the provider is enabled for it. A
  hard factor is not itself a usable credential; a sign-in with it mints
  one, which joins the pool (Q124).

**Credential health of an account.** The server that classifies computes
one of three states for every account that exists and is not retired, from
the vault's account, credential and credential-status entries, never from
device rosters:

1. **`usable`**: the account has at least one usable credential (which
   kinds count is Open Question 34).
2. **`renewable`**: it has no usable credential, but a hard factor can mint
   one unattended. Agent Harbor mints at once, so this state is transient.
   It is not alerted while the mint is in progress (Open Question 36).
3. **`no_usable_credential`**: it has no usable credential and nothing can
   mint one unattended: no hard factor, the policy forbids an unattended
   sign-in, the provider is not enabled for it, or the mint failed. This is
   the state the operator's steer calls highly alertable.

A retired account has no credential health, and a removed one does not
exist.

**The alert.** While an account is `no_usable_credential`, its server
publishes one level-triggered inbox notification for it
([Notification-Routing.md § Level-triggered (condition-mirrored) notifications](Notification-Routing.md#level-triggered-condition-mirrored-notifications)):

- `correlation_id` `account-credentials:<account_id>`, republished on every
  evaluation pass as an in-place update, never a new item or a re-alert;
- its payload names the account, why no credential is usable (each
  credential's reason, and why nothing could mint one), and the remedy: sign
  in again (`ah credentials login`), import or enroll a hard factor, allow an
  unattended sign-in, or retire or remove the account;
- retracted with `retract_by_correlation` when the account leaves the state:
  a credential becomes usable, the operator retires it, or removes it;
- its priority and its routes beyond the inbox are Open Question 37.

**The listing.** Every account the vault lists is listed, whatever its
credential health. An account that is `no_usable_credential` stays in the
main table with its state shown, because it is what the operator must act
on. Retired accounts are the only ones separated from the main table, in
the collapsed group that AL55 designs. An entry that a device's roster
names and the vault does not list is not an account (VAR-AREQ1's
constraint), and the listing leaves it out (Open Question 33).

**Served.** The hub's account list, single account read and SSE `snapshot`
gain `credential_health`, one of `usable`, `renewable`,
`no_usable_credential`, or `null` for a retired account, and
`credential_health_reasons`, the per-credential reasons. They are
additive.

**What the withdrawn design did, and what replaces it.**

| Withdrawn (until 2026-11-21)                                             | Replaced by                                                                               |
| ------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- |
| `no_live_holder`: an account no device reported for 7 days is dead       | Existence comes from the vault, so no holder state ends or hides an account               |
| `expired` / `signed_out` for 7 days: dead and hidden                     | `no_usable_credential`: listed and alerted until remedied                                 |
| Forget and undo, with a tombstone table and `409 has_live_holder`        | `ah credentials remove` on the vault; roster entries the vault does not list are left out |
| `accounts_forgotten` event, `forgotten_by` audit (Open Questions 31, 32) | The vault's own audit of remove and retire                                                |
| `holder-gone-after` setting                                              | Open Question 35: when a rotatable credential's holder makes it unusable                  |

**The conflict with AL-AREQ16, for the operator.** AL-AREQ16 quotes the
operator (2026-11-04): "by default HIDE or clearly separate dead accounts
(expired/signed-out/no-holder/retired) … add a filter or a purge path."
Under the 2026-11-21 steer, two of those four kinds conflict with it:
"no-holder" cannot make an account dead, since a device's absence does not
remove the knowledge of an account; and an "expired/signed-out" account is
the alertable state, which the steer wants in front of the operator, not
hidden. "Retired" is compatible. The "purge path" is the vault's `remove`.
The test entries that prompted AL-AREQ16 are left out as roster entries
the vault does not list, if they are that (Open Question 33). AL-AREQ16 is
the operator's text, so this spec does not change it; it needs the
operator's revision. AL55's device-side design (§ Dead accounts above,
owned by account-limits, not implemented) hides expired and signed-out
accounts after `dead-after` and conflicts the same way.

#### Authorization and scope

- **Who may read the fleet view.** The hub's reads are SDS5 data endpoints
  of the `account-limits` source, as on the daemon: a validated REST
  credential of the hub (a named per-client API key, an `ah login` session,
  the catalog entry's key), or, on the hub host, its GUI token and WebUI
  cookie. A device's named key, which AL16 binds to its device for writes,
  reads the whole fleet view, as its sync pull already reads every device's
  windows today.
- **Scope.** Every query is scoped to the credential's organization (the
  tenant middleware). On the single-user OSS hub that is the operator's
  whole fleet: every device, executor and proxy that pushed.
- **Who may not.** An executor reads nothing: it pushes over QUIC and shows
  no dashboard (AL17). A proxy service token with `account-limits:write`
  writes and reads nothing. An agent session token reads only with the
  `account-limits` grant, which none has by default.
- **Who may push what.** `facts`, `roster` and `device_status` are accepted
  only from a credential bound to a device (a named key with its
  `X-AH-Device-Id`, AL16) or from an executor's SVID identity (`facts`
  only); a proxy service token's batch that carries them is refused `403`
  and stores nothing. An executor's report that carries `roster` or
  `device_status` is refused `bad_request` and stores nothing. The device
  always comes from the credential.

#### Security

AL-AREQ6 holds on every new path:

- The hub credential stays in the processes that resolved it (the daemon,
  the CLI, the TUI). It is never sent to a renderer, never in `view` (which
  names the catalog entry, not its URL or key) and never logged.
- `roster` carries account ids, agents, names and creation times;
  `device_status` the existing collector, refresh and outcome fields. None
  can carry a token, a cookie or a seed, and `reason` and `detail` values
  come from fixed vocabularies.
- The relay re-encodes typed values and forwards no caller credential and
  no caller-chosen target.
- The tests that scan every response, SSE frame and synchronization
  payload for seeded secret byte strings extend to the relay's answers, the
  new batch members, the `ExecutorControl` report with facts, and the
  output of `ah account-limits` and the TUI page.

#### Configuration

```toml
[credentials.account-limits]
# The hub (see "The hub"): a [servers.<name>] catalog name, read from the user
# configuration only; empty = no hub (local_only). Unchanged from AL16.
sync-server = ""
# How long a display read waits for the hub before it serves the local copy.
hub-timeout = "3s"
# The oldest fleet copy the fallback shows; older, it shows this device's own rows.
fallback-max-age = "24h"
```

`hub-timeout` and `fallback-max-age` choose no destination, so any
configuration scope may set them. The key keeps its AL16 name; whether it
should be renamed is Open Question 21.

### REST API

Serves: AL-AREQ4, AL-AREQ6.

The routes are mounted on `ah-rest-server` under `/api/v1/account-limits`,
in their own `account_limits_routes()` group, in the style of
`llm_proxy_routes()` in `server.rs`. The handlers are in
`handlers/account_limits.rs`. Request and response types go in
`crates/ah-rest-api-contract/src/account_limits.rs`, are registered in the
utoipa document (`handlers/openapi.rs`), and are mirrored in
`js-libs/rest-client/src/types.ts`. Every route serves the daemon and the
server alike:

| Method and path                             | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /account-limits`                       | All accounts: `{now_ms, accounts: [{account_id, agent, name, limit_provider, plan_tier, signed_in, availability {state, available_at_ms, reason, stale}, windows [{window_kind, scope, label, used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds, observed_at_ms, freshness, source, source_detail, device_id}], credentials [{device_id, …facts…}], collectors [{collector, last_outcome, last_success_at_ms, next_due_at_ms, backoff_until_ms, refused_requests?, last_variant}], no_limit_source: bool, credential_summary?, vault_credentials?}]}` (`vault_credentials`: the credentials minted in the account, [Vault-Account-Credentials-Operations.md § CLI presentation](Vault-Account-Credentials-Operations.md#cli-presentation-q90)). Query: `provider`, `agent`, `sort=availability\|provider`, `changed_since`. AL3                                                                                                                                                                                |
| `GET /account-limits/{account_id}`          | One account, in the same shape. AL3                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `GET /account-limits/{account_id}/history`  | One window's stored history rows, oldest first: `{now_ms, account_id, window_kind, scope, limit, truncated, rows: [{observed_at_ms, request_elapsed_ms?, label, used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds, source, source_detail, device_id, observation_id, future_skew}]}` (`request_elapsed_ms`, AL57, left out when the row has none). Query: `window_kind` (required), `scope` (default `""`), `since_ms` (inclusive), `until_ms` (exclusive), `before_observation_id` (with `until_ms` only: also the rows observed at `until_ms` whose id sorts before it), `limit` (1-5000, default 1000; a larger one is refused `400`, never clamped). The newest `limit` rows of the range are answered, with `truncated` when older ones were left out (read them with `until_ms` and `before_observation_id` = the first row's `observed_at_ms` and `observation_id`, so rows sharing that millisecond are neither skipped nor repeated). `404` for an account the one-account route does not serve. AL18 |
| `GET /account-limits/events`                | SSE. First a `snapshot` event (the list), then `window_updated`, `credentials_updated`, `refresh_started` (`{refresh_id, account_id, now_ms}`), `refresh_finished` (`{refresh_id, account_id, outcome, collector?, windows, until_ms?, detail?, now_ms}`), `sync_status`. Keep-alive every 15 s, as in `handlers/metrics.rs` `tokens_stream`. AL3 (snapshot, `window_updated`, `credentials_updated`); AL11 adds the refresh events and AL16 `sync_status`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `POST /account-limits/{account_id}/refresh` | Manual refresh. Body `{collectors?: [...], allow_browser?: bool}` (optional; `allow_browser` reserved until AL13). Answers `202 {refresh_id, accounts}`, or `409 {reason, until_ms, detail?}` with `reason` one of `backoff`, `host_cap`, `signed_out`, `invalid`, `no_collector`, `credential_unavailable`, `settings_invalid`; `no_collector` carries `detail: collectors_disabled` when a collector would serve the account but `credentials.account-limits.collectors` leaves its class out; `404` for an account not in the registry, `503` on a server (no scheduler). AL11                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `POST /account-limits/refresh`              | Manual refresh of all accounts, under the same pacing. Always `202 {refresh_id, accounts, skipped: [{account_id, reason, until_ms?, detail?}]}`. AL11                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `POST /account-limits/observations:batch`   | Ingest from devices and proxies (see Multi-device). An element (`observations` and `refreshed`) may carry `request_elapsed_ms` (AL57; `0..=3 600 000`; a value outside is ignored and the reading stored without it, never a `400`; left out when absent). Answers `{acked_through_seq, clock_skew_ms}`, or `409 {reason: local_seq_conflict, resume_after_seq}` when another observation of the device holds one of the batch's numbers. AL15, AL16                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `GET /account-limits/sync/windows`          | The stored latest rows written after `changed_since` (the server's Unix ms), with each observation's `local_seq` and, when the row has one, `request_elapsed_ms` (AL57): `{now_ms, windows: [AccountLimitSyncWindow]}`. What a synchronizing device pulls (see Multi-device, "As implemented"). A data endpoint of the `account-limits` source. AL16                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

**`latest_binding` (EWS10, approved by the operator on 2026-11-21).** An account entry of `GET /account-limits`
and `GET /account-limits/{account_id}` carries, optionally, `latest_binding: {reason,
reset_ordering_decided, at_ms}`: the latest decision by which a new session was bound to the account, as the
proxy host reported it ([Push](#push-every-collection-point-to-the-hub)). It is omitted by a hub that
predates it and for an account never bound through a proxy; it follows the same `serde(default,
skip_serializing_if)` rule as the other optional members, so an older client ignores it. The SSE stream is
unchanged: the dashboard fetches the snapshot again, as it does for pacing. The WebUI shows "ordering decided
this binding" and the reason next to the weekly reset and the unspent share, and nothing when the field is
absent. The contract is `crates/ah-rest-api-contract/src/account_limits.rs`; `public-repo/api/openapi.json`
is regenerated from it.

A fallback's row of `collectors[]` also carries its exercise (AL23, see
[Collector health](#collector-health)): `last_exercise_outcome` (`agree`,
`disagree`), `last_exercise_at_ms`, and `disagrees_with`, the primary
collector it disagreed with in its last three or more exercises in a row.
Each is omitted while unset, so a client of an older server reads them as
absent.

An account with a refresh in flight (AL25,
[In-flight refreshes](#in-flight-refreshes)) also carries `refreshing:
{started_at_ms, collector?, trigger}` (`trigger` one of `scheduled`,
`stale`, `manual`; `collector` omitted while a manual refresh waits for its
turn), in the list, the one-account route and the SSE `snapshot`; it is
omitted otherwise, and the offline reading of the CLI never has it.
`refresh_started` and `refresh_finished` gain an optional `trigger`, set on
the events of unattended refreshes. `refresh_finished` of a probe names the
collector `anthropic.unified_probe`.

From AL26 ([The fallback chain of an active
refresh](#the-fallback-chain-of-an-active-refresh)) an account a refresh of
this daemon reached also carries `last_refresh` and, when one fell back,
`last_fallback`: `{finished_at_ms, trigger, served_by?, source?, outcome,
windows, fell_back, attempts: [{collector, source, outcome, error_code?,
called}]}`, in the list, the one-account route and the SSE `snapshot`; a
server with no scheduler has only those its devices pushed (AL39). `refresh_started` of an unattended run also names
its `collector`, and the stream sends `refresh_recorded` (`{account_id,
last_refresh, last_fallback?, now_ms}`) after every refresh that called a
path (after its `refresh_finished`, for an operator's refresh).

From AL27 ([Banked resets](#banked-resets)) an account whose provider reported bankable resets
carries `reset_credits: {available_count, next_available_at_ms, window, observed_at_ms, freshness,
source, device_id, confirmed}` (`AccountResetCredits::of` over its windows, the one rule every
client applies), in the list, the one-account route and the SSE `snapshot`, from a daemon and a
server alike; it is omitted for an account with no banked-reset row, and a count of 0 is served.
The row itself stays in `windows` (`credits` / `reset_credits`), so `window_updated` carries a
change of it and a client recomputes the field; a client of an earlier build sees one more
`credits` window.

From AL28 ([Pacing and the underutilization score](#pacing-and-the-underutilization-score)) every
account carries `pacing: {state, score, used_fraction, expected_fraction, depleted_window,
nearest_reset_at_ms}` (`ah_account_limits::pacing` over its windows as served, at the response's
`now_ms`), and a registry account `created_at_ms` (when it was added to the registry), in the list,
the one-account route and the SSE `snapshot`. `score` is `null` unless `state` is `paced`; a
depleted account's +infinity is `state: depleted`, since JSON has no infinity. Both fields are
optional on the wire: a server that predates AL28 omits them, and a client then evaluates the same
rule over `windows`. The served `pacing` is a snapshot at `now_ms`; a client that keeps the list
open (the WebUI) evaluates the rule at its own render time, since the expected share grows with
the clock and `window_updated` carries windows only. The `sort` query parameter is unchanged; the
underutilization order is the WebUI's, and a client orders by `pacing` itself.

From AL44 ([The ETA to a limit](#pacing-and-the-underutilization-score)) every account also
carries `limit_eta: {rolling_5h?: {state, at_ms}, weekly?: {state, at_ms}}`
(`ah_account_limits::limit_etas` over its windows as served, at the response's `now_ms`), beside
`pacing`, in the list, the one-account route and the SSE `snapshot`. `state` is `exhausts_at`,
`not_before_reset`, `limited`, `idle` or `unknown`; `at_ms` is the projected exhaustion of
`exhausts_at` and the reset of `limited`, else `null`. A window the account does not report is
left out. The field is optional on the wire: a server that predates AL44 omits it, and a client
evaluates the same rule over `windows` (the WebUI always does, at its render time, for the reason
given for `pacing`).

From AL48 ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03))
an `anthropic` account also carries `five_hour_limit: {state, reason?, verified, evidence?}` and
`plan: {tier, label, raw_tier?}`, in the list, the one-account route and the SSE `snapshot`. The
SSE `window_updated` and `credentials_updated` events carry `five_hour_limit` too, so a client
follows a flip without re-reading the list. Both fields are optional on the wire: a server that
predates AL48 omits them, and a client reads the account as `unknown`, which is the behavior
before AL48. The 5-hour-limit marker rows are never in `windows`. When the state is `absent`, the
superseded account-wide `rolling_5h` row is left out of `windows`, and `pacing` and `limit_eta`
are computed without it (`pacing.basis: "weekly"`, no `limit_eta.rolling_5h`). A client of any
version therefore reads no 5-hour share for such an account.

From AL39 (✓) and AL40 (✓) ([Hub as the source of truth](#hub-as-the-source-of-truth)): ✓ AL40: the list, the
one-account route, the history route and the SSE `snapshot` carry `view` (`{origin, hub?,
as_of_ms, hub_unreachable_since_ms?, reason?, scope?}`; [The `view` object](#the-view-object)), and
the stream sends `view` when it changes, a fresh `snapshot` after it. A device daemon whose `sync-server` names a hub answers
these four reads from the hub (a read-through relay) and accepts `view=local` for its local copy (any other
`view` is `400`); a server that relays to no hub marks its own answers `hub` ([As implemented (AL40)](#as-implemented-al40)).
✓ AL39: the hub's list adds every device's credential facts, the union of the devices' rosters and every
device's collector state, in-flight refreshes and refresh records, which gain an optional
`device_id`; its stream adds `device_status_updated` (and, AL40, a device daemon's adds
`refresh_pushed`: `{refresh_id, account_id, acked, now_ms}`). The batch route gains the optional `facts`, `roster` and `device_status`
members, and its acknowledgement `accepted`. Every addition is optional on the wire.

`account_id` is percent-encoded in paths (`claude%3Awork-a`).

**Change detection for SSE.** While a daemon runs it is the only writer of
`daemon.sqlite` (RA-M1b of the single-instance-work plan). The proxy's passive
recorder posts its observations to the daemon's ingest route, and
`ah credentials usage refresh` and `verify` send theirs through the daemon, so
every write of the account limits tables is made by the daemon through a
notifying store and announced from an in-process broadcast; the SSE source needs
no watcher on SQLite. Only when no daemon answers does a proxy or a command
write the file itself (the daemon-down fallback), and nobody serves a stream
then. On Postgres, where the hub's other processes write the tables, a watcher
still runs while a subscriber is connected: once a second it compares a digest
of the `xmin` of every row of the windows,
facts and collector tables (and, AL39, the hub's device rosters and statuses) (the writing transaction's id: row counts with
`MAX(updated_at_ms)` would miss an update stamped no later than the
maximum, because `updated_at_ms` is the writer's clock). One watcher runs per
database however many subscribe (`ah_local_db::account_limit_changes`). On a
notification each subscriber re-reads its organization's rows and sends an
event for every window, and every account's facts, whose observation differs
from what it last sent. It does not read "rows whose `updated_at_ms` is newer than the
last scan": a writer stamps `updated_at_ms` before it commits, so a write
stamped before one scan and committed after it would never be newer than a
later scan, and would be missed for good.

**Serving the list from memory (Hub Hot-Path Performance R4).** Every
foreground wrapper polls `GET /api/v1/account-limits` every 30 s, so the
reads behind it (the registry, six tables, and each account's 30-minute burn
samples from the observation history) are kept in memory per organization
(`ah_rest_server::account_limits::view`), and a read issues no statement:
it applies only the steps that depend on the clock (the devices' in-flight
refreshes past `REFRESHING_RESTATE_MS`, the runway's lookback, the later
evidence, the freshness). `GET /api/v1/account-limits/{account_id}` and the
account picker read the same view. The change stream above still reads the
store on each notification.

- A write this process makes announces its organization and account, and
  the next read waits for one rebuild, so it sees the write. The rebuild
  re-reads the organization-wide tables, but the history only of the
  accounts written.
- A write seen only by the watcher (another process of a Postgres hub; on
  SQLite there is no watcher) rebuilds the organization in the background, at most once
  every 10 s (`EXTERNAL_REBUILD_INTERVAL`), which bounds the cost at a known
  rate whatever the database's write traffic. Such a write shows in the list
  within those 10 s; on the hub, which writes these tables itself (pushed
  batches, sync, refreshes), every write announces itself.
- The registry file is checked with one `stat` per read and read again when
  it changed (an unreadable registry is still a `503`); the registry
  accounts' other parts are re-read at least every 30 s.
- The watcher's fingerprint does not cover the latest bindings (EWS10), and
  on SQLite it is not specific to these tables
  (`issues/2026-11-26-the-account-limits-change-fingerprints-miss-the-latest-bindings-and-on-sqlite-move-with-every-commit.org`).
  The bindings this process writes announce themselves.

`window_updated` carries `{account_id, availability, window, now_ms}` and
`credentials_updated` `{account_id, signed_in, plan_tier, availability,
credentials, credential_summary?, now_ms}`, so a client updates the account's availability with
the row. `no_limit_source` is a property of the limit provider: true for a
provider no rank of [Provider sources](#provider-sources) can read (a Gemini
API key, and `unknown`), whatever is stored.

**Credential summary (AL4b).** Each account, and each `credentials_updated`
event, carries an optional `credential_summary`, so that the CLI, the WebUI
and any REST client name an account's credentials the same way. It is
computed by one function, `AccountCredentialSummary::of` in
`crates/ah-rest-api-contract/src/account_limits.rs`, from the account's
`credentials` as served; the server fills it, and a client that receives no
summary (a server that predates AL4b) applies the same rule to the facts.
It adds fields only: no existing field is renamed or removed. It holds
kinds, labels, device ids and timestamps, never a token, cookie or seed.

| Field                                                  | Meaning                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent_credential.kind`                                | The coding agent's credential, from the newest device's facts: `api_key` (`static-key`), `setup_token` (a `long-lived-issued-token` of `claude`), `issued_token` (another agent's), `oauth` (`rotating-token`), `oauth_reusable` (a `long-lived-issued-token` that states an access expiry and no issued-token expiry: Google's agy and Gemini CLI logins), `browser_session`; `null` for no kind |
| `agent_credential.label`                               | Its plain name: `API key`, `setup token`, `issued token`, `OAuth` (both OAuth kinds), `browser session`                                                                                                                                                                                                                                                                                           |
| `agent_credential.device_id`                           | The device those facts describe                                                                                                                                                                                                                                                                                                                                                                   |
| `soft.present`, `soft.expires_at_ms`, `soft.device_id` | The soft browser session: the newest facts that state a session expiry or hold a `browser-session` credential (as `plan_tier` is the newest that states a plan)                                                                                                                                                                                                                                   |
| `hard.factor_kinds`, `hard.factor_count`               | The hard credentials: the distinct kinds of the factors enrolled on any device (`totp`, `passkey`, `email`, in that order, then any other kind; an IMAP app password counts as `email`), and the number of distinct factors by kind and label. Factors sync fleet-wide, so the union is taken                                                                                                     |
| `plan_tier_source`                                     | The `source` of the facts row that supplied `plan_tier` (see [CLI](#cli), "Where the plan tier comes from")                                                                                                                                                                                                                                                                                       |

Which expiry a credential badge shows, and how it is phrased, is the
renderer's: it depends on the time of display.

**Which accounts are listed.** A server that holds the credential registry
(the daemon, and the CLI's offline reading of the daemon database) lists
exactly the registry's accounts, with their stored rows. The rows of an
account removed from the registry stay in the store, which never deletes
them (its history is pruned to the retention tiers like any other, AL18),
but that account is not listed, not served by
`GET /account-limits/{account_id}` or its history route (`404`) and sends no SSE event; adding it
back shows its rows again. The dashboard is the operator's current accounts,
and the store keeps the history. A server that holds no registry lists every
account the store has rows for.

**Wiring `/credentials` to the real registry.** AL7 adds
`RegistryCredentialsProvider` (`crates/ah-rest-server/src/registry_credentials_provider.rs`),
an implementation of the existing `CredentialsProvider` trait over
`AccountRegistry`, the factor metadata (`two_factor.rs`) and the
browser-session metadata. Like the view types it fills, it has no field for
secret bytes. `DefaultServerDependencies::build` constructs it whenever the
server holds a registry, in place of the empty `InMemoryCredentialsProvider`;
a server with no registry has no credentials provider (the list is empty and
the by-id routes answer `503`). The in-memory provider stays for tests.

- Each registry account is one view whose `id` is the dashboard's
  `account_id` (`claude:work-a`). Its single lineage is this device's (the
  stored object `keys/{account}/{agent}.json`; `executor` is `local` for an
  executor-scoped kind and `null` for a shared one), with the kind, health
  (`healthy` when signed in, `needs-attention` when signed out or refused,
  `unknown` otherwise), urgency and re-login expiry derived exactly as the
  credential facts are (§ `account_credential_facts`). An account whose kind
  is neither declared nor readable shows `rotating-token`, the conservative
  reading of `CredentialKind::classify`.
- Factors come from the `.meta.json` sidecars (`id` is the label, `autonomy`
  `unknown`: the sidecar records none). A browser session's view is the
  stored cookie list's count, the `https://` origins of its cookie domains
  that are host names (at most 32), and its soonest persistent expiry; a
  cookie's name or value is never read.
- It is read-only: verify, refresh, delete, factor enrollment,
  browser-session capture and reset answer `400` naming the `ah credentials`
  command that does it on the device. Those REST actions over the real vault
  are Credential-Automation M12's deferred file-vault-backed provider.
- The registry belongs to the daemon's single user, so every principal of
  the default organization sees it whatever its cooperative `X-User-Id`, and
  any other organization sees nothing. Being a principal takes a data
  credential: the reads are data endpoints of the `account-limits` source
  (§ Access control below).

`CredentialHealthView` gains an optional `limits_summary`:
`{account_id, availability, worst_window, no_limit_source}`. It is rendered
by the same code as `GET /account-limits`, so the two agree. The worst window
is a `limited` window (the one whose reset is latest, or one with no known
reset), else the window with the highest `used_percent` (the sooner reset
among equals); a credits balance is never chosen, and it is `null` when no
window qualifies. The Credentials page shows the summary in the dashboard's
wording and links it to `/portal/account-limits#<account_id>` (the id
percent-encoded), where the card with that `id` is marked and scrolled to.

**Access control.** The response is metadata, not conversation content.
But account names, aliases (often email addresses) and plan tiers are the
operator's private data, and refresh drives authenticated provider calls.
So, following
[Sensitive-Data-Sources.md § Daemon authentication as implemented (SDS5)](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5):

- `/api/v1/account-limits` is registered as a **data endpoint** in
  `data_endpoint_sources` (`crates/ah-rest-server/src/data_auth.rs`), as a
  new source `account-limits`. On a single-user daemon, the endpoint then
  accepts `AhUiToken` (the Electron GUI and the CLI), the `ah_ui_session`
  cookie (the WebUI) and a validated REST credential. It refuses the
  tenant-zero fallback with `401 data-auth-required`.
- The reads of `/api/v1/credentials` (`GET` and `HEAD` of the list, one
  account, its factors and its browser session) serve the same accounts
  since AL7, so they are data endpoints of the same `account-limits` source,
  with the same credentials and refusals. The WebUI Credentials page shows
  the same sign-in notice on a `401`, and the Electron GUI adds its token to
  those reads (`READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES` in
  `electron-app/src/main/daemon-ui-token.ts`). The other methods on that tree
  are not data endpoints; the registry-backed provider refuses them all.
- An agent session token reaches it only when the session's grant lists
  `account-limits`. That grant is not given by default.
- SDS5 accepts the WebUI cookie on data endpoints for `GET` and `HEAD` only.
  The two refresh `POST`s therefore need a decision; see
  [Open Questions](#open-questions). The proposal: accept the cookie on these
  two routes only when `Sec-Fetch-Site` is `same-origin` and the request
  carries `X-AH-Requested-With: webui`. A custom header forces a CORS
  preflight, which the daemon does not grant to other origins.
- `observations:batch` accepts only:
  - a validated REST credential bound to a device: a named per-client API
    key, or a session exchanged for one, with the `X-AH-Device-Id` header it
    binds on first use (AL16; see Multi-device, "Device identity of a REST
    credential");
  - the QUIC executor identity (through the RPC, not REST);
  - a proxy service token with the `account-limits:write` scope;
  - on the daemon, the session listener's session token, for proxy sink
    (b). Such a session token may write observations only for an account
    the proxy has actually served in that session, as the session ledger
    records it: the session row's current `associated_account`, or a
    `from_account`/`to_account` of the session's `SessionAccountSwitched`
    events (`SessionAccountLedger::record_switch` in `rate_limit_wait.rs`).
    It is not checked against the launch-time binding alone, because after
    a failover the proxy injects an alternate account and its observations
    name that account. An observation buffered just before a switch and
    flushed after it is therefore still accepted. A session the daemon
    holds no row for (a direct `ah <agent>` launch registers only its
    recording) has no ledger; its token, minted for the sandboxed capture
    wrapper (sink (b) above), lists the accounts the launch may record in a
    `limit_accounts` claim, and the write is checked against that list (for
    a session that does have a row, against the ledger and the list). Such
    a token grants no data source, so it reads nothing, and it lives only as
    long as its launch (sink (b) above). A UI credential
    (GUI token or WebUI cookie) is refused on this route: it is a human's
    read credential, not a device's.
- The history read of one account's window,
  `GET`/`HEAD /api/v1/account-limits/{account_id}/history`, also accepts a
  proxy service token with the `account-limits:read` scope (the remote
  proxy's unspent-limits-loss exporter,
  [Loss-Metrics.md § Design](Loss-Metrics.md#loss-design), milestone LSM2b).
  The data-auth layer authenticates the token (an active service token, else
  `401`), checks the scope (`403` without it) and reads under the token's
  organization, on a single-user and a multi-tenant server alike. The scope
  opens no other route: the list, one account, the refresh `POST`s, the
  credentials tree and the ingest refuse it, and `account-limits:write` does
  not read. The history rows carry account ids, readings and the reporting
  devices' ids, never an alias or a secret. A daemon that relays its account
  limits to a hub (AL40) relays this read too, under its own hub credential,
  as it relays every other read of the tree.

  The server takes `device_id` from the credential, never from the payload.

- On a multi-tenant server, every query is scoped to the caller's
  organization (`org_id`) through the existing tenant middleware. Every member of the
  organization sees the usage windows of its pooled accounts, which carry no
  credential. A person's own accounts stay visible only to that person. _Design choice, 2026-12-27._

**Secrets.** The response types have no field that can carry a token,
cookie or seed. `source_detail` is built from a fixed vocabulary
(header-family names, the probe tag `setup-token-probe`, endpoint paths without query strings), never copied
from input. Collector errors are typed codes. Tests scan every response,
SSE frame and synchronization payload for seeded secret byte strings, as
`test_credentials_list_returns_per_executor_health_never_plaintext` does
today.

### CLI

Serves: AL-AREQ4.

The command is **`ah credentials status`**. It fits the existing
`ah credentials` group, where the domain spec places account and telemetry
commands, and the naming of `encrypt-status` and `email-forwarding status`.
A new top-level `ah accounts` would split one domain across two command
trees. The syntax goes in [CLI/credentials.md](CLI/credentials.md).

**`ah account-limits` (milestone AL34)** serves the same view under a verb of its
own, because "what are my limits" is its own question and this command
answers it beside a credential's health. It is not a second implementation:
it maps its arguments onto the same `StatusOptions` and calls the same
`run_status`, so the table, the single-account view and the `--json` shape
are identical by construction, and a test pins the mapping. The reading path
keeps its one seam — the daemon connection — which milestone AL33 switches to
the fleet hub, so both verbs move to the merged fleet view together. Whether
this command keeps its limits table afterwards is open (AL34).

✓ The operator decision of 2026-10-30 makes `ah account-limits` the
dashboard's own read verb (implemented by AL42), pulled from the hub (AL42; see
[`ah account-limits`](#ah-account-limits) below). The reasoning above still
holds for credential management: `ah account-limits` manages nothing. It
is named as its REST path (`/api/v1/account-limits`) and its WebUI route
(`/portal/account-limits`) are. `ah credentials status` stays the
credential-centric view, with `--refresh` and `--history`.
`ah accounts` ([Account-Onboarding.md](Account-Onboarding.md)) stays the
front door for adding accounts.

The syntax of `ah credentials status`:

```text
ah credentials status [ACCOUNT] [OPTIONS]

DESCRIPTION
  Show usage-limit windows, reset times, availability and credential expiry
  for every account (or one account), from the daemon's account-limits store.
  Never prints a secret.

OPTIONS
  --provider <P>        Filter by limit provider (anthropic, openai-chatgpt, ...)
  --agent <A>           Filter by agent
  --sort <availability|provider>   Default: provider
  --json                Machine-readable output (the REST list shape)
  --watch               Keep the view live (SSE). With --json, print one JSON
                        event per line (NDJSON) instead of redrawing
  --refresh             Request a manual refresh first and wait for it
                        (bounded by --timeout-seconds, default 120). AL11
  --history <WINDOW>    Print history for one window kind (requires ACCOUNT);
                        --since <DURATION|RFC3339> bounds it. AL18
```

AL4 delivers the read-only command: the table, `--json`, `--watch`,
`--provider`, `--agent` and `--sort`. AL11 adds `--refresh` (with
`--timeout-seconds`) and the `refresh-usage` alias; AL18 adds `--history`.

As built (AL27, [Banked resets](#banked-resets)): an account whose provider reported bankable
resets gains a note in the OTHER column after its other windows, `resets: 3 banked` (Codex),
`resets: 1 available` or `resets: next: 18:00` (Claude), with `(stale)` when the reading is
stale and `(passed; not observed since)` when a stated next availability has gone by; 0 is shown
(`resets: 0 banked`), and an account without the feature has no note. The banked-reset row is
never counted among the OTHER windows or drawn as a credits balance. The single-account view
lists it as `banked resets` with its source and age, and `unconfirmed` for a Claude account.
`--json` carries the served `reset_credits`; `--watch` recomputes it when a `window_updated`
changes the row.

As built (AL18): `ah credentials status <account> --history <WINDOW>`
reads `GET /account-limits/{account_id}/history` of the one account ACCOUNT
names (a name several agents share is refused: name it as
`<agent>:<name>`), or, with no daemon reachable, the same rows from the
database read-only through the route's own reader
(`read_account_limit_history`), with the offline note. WINDOW is a window
kind, or `5h` for `rolling_5h`. `--since` takes a duration back from now
(`90m`, `36h`, `7d`, `2w`) or an RFC 3339 time; `--scope` names a scoped
window (`opus`); `--limit` (1-5000, default 1000) keeps the newest rows.
The table prints one line per stored reading, oldest first (OBSERVED in
local time, USED, STATUS, RESET, SOURCE, DEVICE), with a footer when older
rows were left out; `--json` prints the route's answer. It conflicts with
`--watch` and `--refresh`.

As built (AL11): `--refresh` lists the selected accounts, opens the event
stream, posts one `POST /account-limits/{account_id}/refresh` per account
(retrying a `503` while a daemon it has just started brings its scheduler
up: one grace of at most 20 s for the whole command, never past the
timeout), waits for each `refresh_finished` within the timeout, and then
prints the view as without `--refresh`. Each account's outcome is one
line on stderr in plain words, so `--json` stays the list alone; an account
that cannot be refreshed (no collector, a backoff, an expired access token)
is reported, not an error. With no daemon reachable it
prints the stored state and exits non-zero.

As built (AL25): a setup-token Claude account is refreshed by the probe
(`refresh claude:<name>: refreshed by a one-token probe of the Messages API (2
windows)`), whether or not unattended probes are on; within its
`probe.min-interval` it prints `not refreshed: probed recently; next probe
allowed at 14:32`, and an opted-out account `not refreshed: probes are
turned off for this account (credentials.account-limits.probe.exclude-accounts)`.
Without `--refresh` the table never waits: an account whose refresh is in
flight shows `refreshing…` after its age (`3h proxy (stale) · refreshing…`),
and the single-account view adds a `Refreshing:` line with its start, trigger
and collector.

The default table has one row per account and one column per common window
(as revised by AL4b, below):

```text
ACCOUNT                        PLAN  5H          WEEKLY     OTHER            AVAILABLE    CREDENTIAL               SESSION · 2FA      AGE
claude:work-a                  max   72% ↺1h12m  41% ↺3d4h  -                now          setup token · 355d left  9d · TOTP+passkey  3m proxy
claude:fresh-b                 -     —           —          —                no data yet  setup token · 364d left  none · TOTP        —
claude:ci-key (anthropic-api)  -     —           —          —                no data yet  API key · no expiry      -                  —
codex:team-1                   -     12% ↺4h40m  97% ↺18h   -                now          OAuth access · 6h left   -                  28m api
grok:web                       -     —           —          —                no data yet  session · 9d left        9d · none          —
amp:main                       -     -           -          no limit source  unknown      -                        -                  -
— no data yet: run a prompt with the account to populate it, or `ah credentials status --refresh`
```

`↺` precedes the time until reset. A rolled-over window prints its reset
time only, `reset at 14:05` (AL51). Accounts that are signed out print
`signed out` under AVAILABLE. The account names and values above are
invented.

**Display revision (AL4b).** The operator's review of real output asked for
a table that names things plainly. Its rules, specified in full in
[CLI/credentials.md](CLI/credentials.md) § `ah credentials status`:

- **No PROVIDER column.** The agent prefix of ACCOUNT (`claude:`, `codex:`,
  `agy:`) implies the limit provider (`limit_provider_for(agent, None)`).
  Only an account whose provider differs from the implied one shows it,
  in parentheses after the account. `--json` keeps `limit_provider`, and
  `--provider` keeps filtering on it.
- **PLAN only when known.** The column is printed only when at least one
  listed account has a `plan_tier` (see "Where the plan tier comes from"
  below); otherwise every cell would be `-`.
- **No data yet is not unknown.** An account whose limit provider has a
  readable source ([`LimitProvider::has_limit_source`](#provider-sources),
  served as `no_limit_source = false`) and no window yet prints `—` in the
  window and AGE cells, `no data yet` under AVAILABLE, and a one-line footer
  under the table. `unknown` and `no limit source` are kept for providers no
  source can read.
- **CREDENTIAL is a badge** naming the coding agent's credential kind and
  the expiry that decides whether it works, rounded down to one unit:
  `setup token · 355d left`, `OAuth access · 6h left`,
  `OAuth refresh · 30d left`, `OAuth · refresh not stated`,
  `session · 9d left`, `API key · no expiry`, `setup token · expired`. The
  kind is the summary's (below). The signed-in state never replaces the
  badge (AL-INVALID-FIX): `signed out` or `invalid` is shown under
  AVAILABLE and on the single-account view's "Signed in" line, so a refused
  credential still says what it is and when it expires.
- **Countdown horizon.** No expiry more than 365 days ahead is counted down
  (a Claude setup token, the longest-lived credential named here, lasts a
  year; a browser cookie at most 400 days, RFC 6265bis § 5.6.1). Beyond it
  a badge says `>1y` (`issued token · >1y left`), and an access-token
  expiry that far ahead reads `OAuth access · expiry implausible`: OAuth
  access tokens live hours to days, so such a value is a placeholder or a
  timestamp in the wrong unit (an epoch-milliseconds `expiresAt` read as
  seconds lands ~50,000 years ahead), never a "26733d left" countdown. The
  single-account view still prints the stored time, and the WebUI card
  follows the same rule ("in >1y", "Implausible (2100-01-01)").
- **SESSION · 2FA** is a second short badge, the soft browser session and
  the hard factors ([Credential-Automation.md § The Soft and Hard Credential
  Model](Credential-Automation.md#the-soft-and-hard-credential-model)): the
  session's time left, a middle dot, and the enrolled second factors, as
  `9d · TOTP+passkey`, `none · TOTP`, `9d · none`. The header names the two
  halves in plain words, so the cells need no nouns. It is printed only
  when some account has a session or a factor.
- **`ah credentials status <account>`** prints the single-account view
  instead of a one-row table: the agent credential's kind and its access,
  refresh and issued-token expiries, last verification and refresh urgency;
  the soft session and its expiry; every hard factor by kind and label;
  the plan with its source; and every window with its source and age.
- The common case (setup tokens without a plan, a session and factors, one
  extra window such as a scoped weekly, no inline provider, no stale
  reading) fits 120 columns; this is a unit test.

**Where the plan tier comes from.** `plan_tier` is the newest credential
facts row that states one ([`account_credential_facts`](#account_credential_facts-expiry-and-health-latest-per-account)),
and `credential_summary.plan_tier_source` names that row's `source`. As built
(AL1, AL6), the sources are:

- `credential_metadata` (AL6): the registry's `telemetry.plan_tier`, which
  `ah credentials verify` and the legacy usage refresh write when the
  provider reports a tier, else the plan the stored credential itself names:
  Claude's `claudeAiOauth.subscriptionType`, or the `chatgpt_plan_type` claim
  of a Codex id token;
- `legacy_accounts_toml` (AL1): the one-time import of the `accounts.toml`
  snapshot.

A Claude setup token (`CLAUDE_CODE_OAUTH_TOKEN`) carries no
`subscriptionType`, and an agy login names no plan, so those accounts have
no tier until a collector reports one. The provider API collectors (AL12;
for example Gemini's `currentTier`) and the browser collectors (AL13, the
provider's plan page) store the plan they read in their facts rows; until
then the PLAN column is hidden when no listed account has a tier. The
Anthropic usage body names no plan, so `anthropic.oauth_usage` stores none:
a Claude login's tier stays the stored `subscriptionType`.

**Transport.** The command connects to the local daemon. If the daemon is
not running, it is started by the existing auto-daemonization path
([Auto-Daemonization.md](Auto-Daemonization.md)), and the command
authenticates with a GUI-scoped token minted over the control socket
(`MintUiCredential`; SDS5 says CLI reads arrive that way). If no daemon can
be reached, the command opens the daemon database read-only, prints the
stored state, and says "daemon not running; showing stored observations".

As built (AL4): the stored state is rendered by the REST server's own list
builder (`read_account_limits_list`), so the offline table and JSON are the
ones the daemon would serve, and the note goes to stderr so that `--json`
output stays parseable. A daemon that answers but refuses (a sandboxed
caller, an HTTP error) is an error, not the fallback. Each `--watch --json`
line is `{"event": <name>, "data": <payload>}`, the first one the
`snapshot`; a watched table is redrawn on every event and re-read every 30 s
so that countdowns, presumed resets and staleness move, and a watch whose
stream drops reconnects (with a new token and a new snapshot). Ctrl-C ends a
watch with status 0. Off a terminal the table is unstyled and never
truncated. The token is a connection-bound GUI token
([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) § SDS5): the command
holds the control-socket connection it was minted on, and the daemon revokes
the token when that connection closes, so no run, not even a killed one,
leaves a live token behind. A credits window prints its balance
(`credits 50.00`, `credits 12.50 usd`, `credits unlimited`), never a
percentage. With no daemon, a database that has no account limits store yet
is an error that says so; the reader never migrates it.

✓ **Transport from AL42** (implemented; [As implemented (AL42)](#as-implemented-al42)). `ah credentials status` is a display surface,
so it reads the hub through the hub-view reader
([Pull](#pull-every-display-surface-from-the-hub)): directly, with the
catalog entry's credential, not through the daemon. The daemon is no
longer started for a plain read; the paragraph above becomes the fallback
path. When the hub cannot be read, the command reads the local copy (the
daemon's routes with `view=local`, else the daemon database read-only, as
above), prints the fallback line on stderr ("Hub hub-a unreachable since
13:02; showing this device's local copy as of 12:58") and exits 3, as
`ah account-limits` does. The AL16 sync line becomes the view line. It
gains `--hub <NAME>`, `--local` and `--no-fallback` with the meanings of
[CLI/account-limits.md](CLI/account-limits.md). `--refresh` still asks the
**local daemon**, whose scheduler is the one that refreshes (starting it as
today), waits for each account's `refresh_finished` and then for
`refresh_pushed`, and only then reads the hub, so the printed view holds
the refreshed reading. `--history` reads the hub's history route, which
holds every device's readings. The single-account view and the badges are
unchanged; their facts now come from every device.

**`ah credentials refresh-usage`** stays as a compatibility alias for
`ah credentials status --refresh [ACCOUNT]`. Its foreground loop is removed.
The `--once` flag is accepted and ignored. A manual pass no longer requires
the opt-in (milestone AL11 resolved the issue that recorded the old
behaviour).
`ah credentials verify --json` keeps its `usage` object, now read from the
store.

#### `ah account-limits`

⚠ Built by AL34 as the same view as `ah credentials status`, reading the
local daemon (above). AL42 (operator decision of 2026-10-30; implemented,
see [As implemented (AL42)](#as-implemented-al42)) makes it the
dashboard on the command line: the fleet view, pulled from the hub. Its
syntax, options and exit codes are in
[CLI/account-limits.md](CLI/account-limits.md); this section states its
design.

- **The form stays AL34's.** `ah account-limits [ACCOUNT] [OPTIONS]`: no
  ACCOUNT prints the table, an ACCOUNT the one-account detail, and
  `ACCOUNT --history <WINDOW>` the window's stored history. Every form
  reads the hub through the hub-view reader, with `--hub <NAME>` (a catalog
  name, never a URL) or else `credentials.account-limits.sync-server`. The
  reader is the hub implementation of the seam AL34 kept,
  `credentials::status::DaemonConnection`, so `ah credentials status`
  moves to the hub with it.
- **The same table as the WebUI.** The table prints the
  [dense table](#webui-dashboard)'s columns in its order (ACCOUNT, 5H,
  WEEKLY, RESETS IN, RESETS, DATA: the WebUI's "Resets in" and, since
  AL44's rename, "Resets" for the bankable resets), sorted by default by the
  [5-hour underutilization score](#pacing-and-the-underutilization-score),
  evaluated at the command's clock as the WebUI evaluates it at its render
  time. `--sort` offers the WebUI's other orders besides AL34's
  `availability` and `provider`. The ideal-burn marker is printed in words:
  a 5H or WEEKLY cell reads `42% under` or `61% over` (the used share
  against `expected_pct`), `100% full` for a depleted window, so the
  comparison never rests on color. This is where the verb stops being
  byte-identical to `ah credentials status` in its table (its `--json`
  stays the shared REST shape, with `view`); whether it should is Open
  Question 22.
- **No 5-hour limit (AL48).** For an account whose 5-hour limit is absent
  the 5H cell reads `no 5h cap`, never a share, a word or an ETA, and the
  plan reads `Ultra`, `Max`, `Pro` or `Max or Ultra`
  ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
  `ah credentials status` uses the same cell and labels.
- **The detail** prints the row detail: every window with its status,
  absolute reset, raw numbers, pace, source and device; the banked resets;
  the availability; every device's collector state and last refresh; the
  credential badges of `ah credentials status`.
- **Real time.** `--watch` subscribes to the hub's event stream and redraws
  on every event and every second (countdowns and the pacing move with the
  clock). With `--json` it prints NDJSON events, `view` among them.
- **The fallback.** As every surface: the local copy when the hub cannot be
  read, marked on stderr and in `view`, with a distinct exit status (3), so
  a script cannot mistake it for the hub's view. `--local` reads the local
  copy on purpose (exit 0); `--no-fallback` never reads it (exit 4 when the
  hub cannot be read).
- **Refresh.** `--refresh` (AL34, from `ah credentials status`) stays an
  action of this device's scheduler: it asks the **local daemon** (starting
  it, as today), waits for `refresh_finished` and `refresh_pushed`, and
  then reads the hub, as `ah credentials status --refresh` does
  ("Transport from AL42" above). A plain read never starts the daemon: it
  needs the daemon only as a source of the local copy, which it can also
  read from the database.

#### As implemented (AL42)

Both verbs call one entry point (`ah_cli::credentials::status::run_status`), which reads through
`ah_cli::credentials::hub_view`: the hub implementation of the seam AL34 kept, over
`HubViewReader` with the process's own catalog credential. `ah account-limits` renders the dense
table (`ah_cli::credentials::dense_table`); `ah credentials status` keeps its own table (Open
Question 22, decided by the operator on 2026-11-04 as built). Where the text above left a choice open, it was made so:

- **No hub configured.** Without a `sync-server` and without `--hub`, the local daemon is the
  whole view, as before AL42: it is found or started, and with none reachable the database is read
  read-only with the offline note. The answers are marked `local_only` (the daemon marks its own;
  the database read is marked by the command), and the line is "This device's data only (no hub
  configured)". This keeps a hub-less device's staleness refresh (AL25), which runs in the daemon
  the command starts. `--no-fallback` there prints nothing and exits 4: the local copy is all
  there is. For the same reason, with no daemon reachable and no database the command can read
  (none, or one without the account limits store), nothing is printed but the reason on stderr,
  and the status is 4 ("no local copy exists"), not 1.
- **The local copy without starting a daemon.** With a hub, the copy is a running daemon's routes
  with `?view=local` (its control socket answering within 2 s; a GUI token minted on it, as
  before), else the daemon database opened read-only and rendered by the REST server's own local
  readers (`ah_rest_server::account_limits::relay::StoreLocalCopy`, which the daemon's
  `DaemonLocalCopy` shares). The `own_device` scope is always read from the database, which the
  daemon's routes do not filter. The copy's time is the daemon's `?view=local` `as_of_ms`, else
  the database's sync cursor for the hub. A watch serving the copy re-reads it every 2 s and
  sends a snapshot only when it changed.
- **Where the line goes.** The view line goes to stderr for every origin but the hub's, with
  `--json` too. For the hub's own view, `ah account-limits` prints "Fleet view from hub hub-a · 6
  accounts" as the table's title on stdout, and `ah credentials status` prints "Fleet view from
  hub hub-a" on stderr, where the AL16 sync line was. A watch puts every line at the top of its
  redraw. The own-device line names `fallback-max-age` ("older than 24 h"), which the CLI reads;
  a history's fallback says "local history".
- **Exit statuses.** `main` exits with the status a `LimitsExit` error carries, after the command
  said why on stderr: 2 for a `--hub` URL (refused by the argument parser) or a name the catalog
  does not have, 3 after printing the copy in the hub's place, 4 when neither the hub nor a copy
  could be read. A `--refresh` no daemon could make prints the view and exits 1. A configured
  `sync-server` that names no usable entry is the fallback with `reason: refused`, as on the
  daemon, not a usage error.
- **The order at the command's clock.** `underutilization`, `nearest-reset`, `alphabetical` and
  `age` are evaluated by the command at its own clock, with the presumed reset of a rolled-over
  window applied there too; `availability` and `provider` are the server's orders, and since AL45
  `provider` is evaluated again at the command's clock (its order within a provider reads the
  windows; [Pacing and the underutilization score](#pacing-and-the-underutilization-score)). The
  `--json` list is in the chosen order.
- **The table.** The columns are ACCOUNT, 5H, WEEKLY, RESETS IN, RESETS, DATA: the WebUI's
  "Resets in" and "Resets" (AL44 renamed the bankable column, at the operator's request). The
  ideal-burn word compares the used share with the elapsed share of the window, without the score's floor (the
  marker of § Pacing); a window without a reset or a length shows its share alone. The row detail
  (ACCOUNT) is `ah credentials status`'s single-account view with the 5-hour pace added ("5h
  pace: 0.40× ideal pace").
- **`--hub-timeout`** takes the configuration's duration syntax within `hub-timeout`'s bounds
  (1 s to 60 s); out of range is a usage error.

### WebUI dashboard

Serves: AL-AREQ1, AL-AREQ2, AL-AREQ4.

The dashboard has its own route, `webui/app/src/routes/portal/account-limits.tsx`
(the page View and ViewModel in `webui/app/src/pages/account-limits/`),
with nav label "Account limits". It is not a tab of the Credentials page,
and it does not reuse `portal/usage.tsx`, which is Agent Harbor's own
billing usage. Its parts:

- the component `webui/app/src/components/portal/AccountLimitsDashboard.tsx`;
- the framework-free view model
  `webui/shared/src/viewmodel/account-limits-vm.ts`, in the pattern of
  `credentials-vm.ts`;
- the client methods `listAccountLimits`, `getAccountLimitHistory`,
  `refreshAccountLimits` and `subscribeAccountLimits` (SSE through
  `js-libs/sse-client`) in `js-libs/rest-client`.

The page shows:

- **Sorting (AL28).** A "Sort" control orders the accounts. The default is **5h
  underutilization**, most underutilized first, with unknown and then depleted accounts last
  (weekly-depleted by the weekly reset, then 5h-depleted by the 5-hour reset; AL45).
  The other orders are nearest reset, alphabetical, account age (oldest first), soonest available
  and by provider; [Pacing and the underutilization score](#pacing-and-the-underutilization-score)
  defines each. The column headers "Account", "5h limit" and "Resets in" select their orders too
  (`aria-sort`). Only "by provider" groups the accounts, one table per limit provider; every other
  order is one flat table. The choice is kept in the browser (`localStorage`). There are filters by
  provider and by state (available, limited, signed out, stale).
- **Dense table (AL28, AL-WEBUI-DENSE, operator requirement 2026-10-26).** One compact row per
  account, information first. The row's columns, most important first:
  1. **Account**: the provider's **icon** (AL44), then the name, and under it the agent as a
     badge and the plan when known. The icon replaces the provider label to save width: a
     rounded monogram badge in a per-provider hue (`Cl` Claude subscription, `CG` ChatGPT / Codex,
     `GC` Gemini Code Assist, `Co` GitHub Copilot, …; the view model's `providerMark`), never a
     provider's logo or other brand artwork. Its accessible name and hover text are the provider
     label (`role="img"`, `aria-label`, `title`), and a provider without a mark gets a neutral
     grey badge with the first letters of its id.
  2. **5h limit**: a bar of the account-wide `rolling_5h` window's used share and the
     **ideal-burn marker**, a vertical line at `expected_pct = elapsed / length × 100`. The fill is
     green at or left of the marker (under ideal burn) and amber right of it (over). A depleted
     window is drawn full and red. From AL44 no percentage is printed beside the bar (the bar
     shows the consumption): the share stays in the meter's `aria-valuenow`, its value text and
     hover text, and in the row detail. Under the bar, the window's **ETA to its limit**
     ([The ETA to a limit](#pacing-and-the-underutilization-score)) in a compact phrase:
     "limit in ~1h40m" (`exhausts_at`; amber), "ok until reset" (`not_before_reset`), "limited"
     (`limited`; red), "idle" (`idle`), and nothing for `unknown`; the absolute time is on
     hover ("At this rate the 5h limit is reached at Thu 15:00").
  3. **Weekly limit**: the same, for the account-wide `weekly` window.
  4. **Resets in**: the compact time to the 5-hour and the weekly reset (`2h14m`, `3d6h`), with
     the friendly absolute time on hover.
  5. **Resets** (named "Bankable" before AL44; the operator's rename): the card field
     `bankableResets` (AL27) by its `label` (`3 banked`, `0 banked`, `1 available`,
     `next: 18:00`). An unconfirmed mapping (Claude, U) is marked `?`, and a stale reading
     `stale`. With no reading the column tells two cases apart (the card field
     `bankableSupported`): a provider without the feature (any but Claude and Codex) shows a
     greyed dash titled "This provider reports no reset count", and a Claude or Codex account
     whose count was not observed yet shows a plain dash titled "No reset count observed yet"
     (the feature is there; the reading is not yet). The test ids (`account-limits-bankable-…`)
     and the card field names keep the AL27 word.
  6. **Data**: freshness and age of the newest reading, then its source (`fresh · 3m ago ·
proxy`), or "Refreshing…" with a pulsing dot while a refresh is in flight (AL25/AL26, from the
     stream). The dot is green for fresh, amber with the word "stale" for stale, red for held,
     grey for "reset since". From AL44 a manual refresh's result for the row shows here too: an
     account "Refresh all" skipped or could not refresh reads its short reason, and an accepted
     account still waiting for its turn reads "queued" ([Refresh scheduler](#refresh-scheduler),
     "Refresh all, per row").

  **Times (AL44).** No raw timestamp appears on the page: a time is relative ("in 3h 10m",
  "2d ago", the compact `2h14m` in the table), and its absolute form is a friendly local time,
  in the browser's time zone, on hover and in the detail: "15:00" today, "Thu 15:00" within the
  coming or past week, "Oct 31, 09:30" beyond it, and "Oct 21, 2025" with a year other than the
  current one. A credential factor's enrolment date and an implausibly distant expiry read the
  same way.

  **Style (AL44).** The table uses the portal's design tokens only. Its header is small
  uppercase muted text on the inset surface, rows have even padding and hover with the hover
  surface, numbers are tabular, and the bars are 6 px rounded tracks of the same width with a
  1 px marker, legible in both themes. The open row's detail sits on the inset surface with its
  sections in two columns from `md` up.

  The row's colors always come with words: each bar is a `role="meter"` whose value text says
  "5h limit 42% used, ideal burn 50% by now (under ideal burn)". **Responsive collapse**, least
  important first: below `lg` the Data column drops its source, below `md` the Data column goes
  and its dot moves into the Account cell, and below `sm` the agent and plan line goes. The
  bars, the reset times and the Resets count stay. On the narrowest screens the table scrolls
  sideways inside its frame.

- **Row detail (accordion; AL28).** The account's name is a button (`aria-expanded`,
  `aria-controls`). Enter, Space or a click opens the row's detail and closes any other: one
  detail is open at a time. A link to `#<account_id>` opens that row. The detail holds everything
  the AL5 card showed: every window's meter with its status flag and its absolute reset time, the raw numbers
  (`36 / 50 messages`), the 5-hour pace (`0.40× ideal pace`), the availability, the banked-reset
  details with their as-of time, the provenance, the refresh record and last fallback (AL26), the
  collector notes, the per-account Refresh button, and the credential expiry. The accordion
  replaced the card grid, so the **"One card per account"** items below now describe the row
  detail:
  - A **meter per window**, with label, percent bar and used/limit when
    known. A live countdown to `reset_at` ticks client-side every second
    and is re-based on each SSE update. The meter is colored by status.
  - (AL27, [Banked resets](#banked-resets)) A **Resets** line for an account whose provider
    reported bankable resets, never a meter: `3 banked` (Codex), `1 available` or
    `next: 18:00` (Claude), with the as-of age, `stale`, and `unconfirmed` for the Claude
    mapping (U). The view model's card field `bankableResets` (`{count, nextAvailableAtMs,
window, label, confirmed, stale, age, source}`, or `null` when there is no reading, with
    `bankableSupported` saying whether the provider has the feature at all) is the one the
    AL-WEBUI-DENSE table's "Bankable resets" column renders, by its `label`; it is read from
    the banked-reset row so that a `window_updated` moves it.
    A rolled-over window shows "reset 14:05 — not observed since" with no
    share and no meter (AL51; it showed a dashed presumed-0 bar before).
  - **Credential expiry**: access, refresh, issued-token and session expiry,
    each with the severity of `expirySeverity` in `credentials-vm.ts`, which
    is reused. The signed-in state, plan tier and last verification. A
    factor list (kind, label, health; never a seed or code). Per-device rows
    collapse behind "N devices". From AL4b the card names the agent
    credential with the label of `credential_summary` ("setup token",
    "OAuth", "API key", "browser session"; the CLI's words), and shows a
    soft/hard line from it: "Soft: session 9d · Hard: TOTP + passkey", or
    "Soft: none · Hard: none enrolled".
  - **Provenance**: the source (proxy, API, browser, agent output), the age
    with a freshness badge (fresh, stale), and the device. A collector
    problem shows as a note, for example "Collector needs update (drift)"
    or "Backoff until 14:20 (provider throttled)". While a refresh is in
    flight (AL25, the account's `refreshing`) the card notes "Refreshing…
    (started 12s ago)". From AL26 the mark follows the stream (it
    appears on `refresh_started` and goes on `refresh_finished`, for the
    daemon's own refreshes too), and a line names the path that served the
    last refresh and, when it fell back, what the paths before it answered
    ("Last refresh 2m ago via browser, after provider API: error
    (status_5xx)"), with a second line for an earlier fallback. A setup-token card notes that an OAuth login is
    refreshed for free, and that this one is read by a bounded probe.
  - **Availability**: "Available now", "Available in 22m", "No data yet"
    (a provider with a readable source, nothing observed yet; AL4b) or
    "Unknown (signed out)".
  - A **Refresh** button (AL11b). It is disabled while a refresh runs and
    during backoff, with the reason. It shows the outcome when
    `refresh_finished` arrives. As built (AL11b): the toolbar also has
    "Refresh all" (`POST /account-limits/refresh`), whose summary line counts
    the accounts it started and skipped while each card shows its own
    outcome. The button is enabled until the daemon says otherwise. The list's
    `collectors` are only those with bookkeeping (a collector that never ran
    for the account has none), and it does not say which collectors the
    daemon's settings allow; the daemon refuses with `backoff` only when every
    collector that could serve the account is backing off, and AL12b and AL13
    add a second collector per account. A backoff on the list therefore does
    not mean a press would be refused, and disabling on it would block
    refreshes another collector serves. The `409` is the authority, and the
    button then waits until its `until_ms` (a `backoff`, `host_cap`, or a
    `throttled` outcome). The card's collector note already shows a listed
    backoff and its reason before any press ("Backoff until 14:20 (provider
    throttled)"). It uses
    `aria-disabled` rather than `disabled`, so the pressed button keeps
    keyboard focus, and the outcome line under it is a polite live region.
    The words follow `ah credentials status --refresh` ("Backing off until
    14:32", "No refresh source yet for this account", "No refresh source: a
    Claude setup token can't read the usage API …"). A refresh that has not
    reported back after 120 s (the CLI's default timeout; a stream that
    dropped meanwhile loses its events) releases the button. A card with no
    limit source has no button.
  - A **"No limit source"** state for providers that expose none (for
    example a Gemini API key). This is not an error.
- **Live updates.** The page subscribes to the SSE stream and applies
  `window_updated` events in place. Polling every 60 s is the fallback when
  SSE is unavailable.
- **Sync status (AL16).** A header line reads "Merged from server <name>, last sync
  12s ago", or "Server <name> unreachable since 13:02 — showing this device's
  data", or "This device's data only (no sync server)"; nothing on a server.
  The view model's `toSyncLine` words it, from the list's `sync_status` and
  the SSE `sync_status` event. `ah credentials status` prints the same line
  on stderr above the table (and in a `--watch` redraw), never into `--json`.
- ⚠ **The view line (AL41, [Hub as the source of truth](#hub-as-the-source-of-truth)).**
  The page's data is the hub's view, read through the daemon's relay; the
  page's requests do not change. The header line is then worded from `view`
  (the view model's `toViewLine`, which replaces `toSyncLine` as the
  header): "Fleet view from hub hub-a · live" for `hub`; for
  `local_fallback` a warning banner, not a quiet line, "Hub hub-a
  unreachable since 13:02; showing this device's local copy as of 12:58"
  (or "… this device's own readings only (the fleet copy is older than
  24 h)" for `scope: own_device`); "This device's data only (no hub
  configured)" for `local_only`. The banner is a `role="status"` region, so
  a switch is announced, and a `view` event replaces it in place. The AL16
  `sync_status` stays as a second line only when this device's own
  readings are not reaching the hub ("This device's readings have not
  reached hub hub-a since 13:02"). `device_status_updated` updates the
  "Refreshing…" marks and the refresh lines of every device's refreshes;
  the detail names the device that refreshed ("Last refresh 2m ago on
  dev-desk via provider API"). A Refresh press still posts to the daemon,
  and its outcome line waits for `refresh_pushed` before it says the
  reading is in ("Refreshed; the hub has it").
- **Link from the Credentials page (AL7).** Each account row on the existing page
  links to its card here, and shows `limits_summary`.
- **Sign-in notice.** A WebUI that has not signed in (`401
data-auth-required`) shows the same notice that the history sidebar shows
  (naming `ah webui --open`), not an empty list.

#### Numeric usage coloured by severity (AL54, planned)

☐ Planned. Serves: AL-AREQ15, AL-AREQ1, AL-AREQ4. Milestone AL54 (operator,
2026-11-04).

**What it replaces.** Today the 5-hour and weekly cells draw the used share
as a bar. Each surface gives the bar the colour of its **pace**, not of consumption.
The WebUI's `PACE_FILL` in `AccountLimitsDashboard.tsx` is green at or under
the ideal-burn marker, amber over it, and red when depleted (the view model's
`PaceTone`, `toLimitBarModel`). The TUI's `bar_view` in
`crates/ah-tui/src/account_limits/view_model.rs` maps `dense::Pace` `Under`,
`Over` and `Full` to `Tone::Ok`, `Warning` and `Limited`. The surfaces print
the number differently:

- the WebUI prints no percentage, because AL44 removed it at the operator's
  request (2026-10-30);
- the TUI prints only the pace word, `under`, `over` or `full` (AL43);
- `ah account-limits` prints `42% under` (`credentials::dense_table`);
- `ah credentials status` prints `72% ↺1h12m` (`window_cell_in` in
  `crates/ah-cli/src/credentials/status.rs`), with no colour on a terminal.

So 92 % used early in a window reads green on the WebUI when the pace is
under the marker. **This supersedes AL44's "no percentages beside the bars"
and AL43's "no percentage is printed in a row"**: the operator now asks for
the number, coloured by how much is consumed. **It also removes the bars.**
Open Question 28 is open, and this section is drafted for the 5h and weekly cells to show numbers only, with no bar and no toggle, on the WebUI, the TUI,
`ah account-limits` and `ah credentials status`.

**The severity of a window** is one pure function in Rust and TypeScript,
like the pacing rules: `ah_account_limits::usage_severity(used_percent,
status, now_ms)` and the view model's `usageSeverityOf`. Shared vectors
(`crates/ah-account-limits/tests/fixtures/severity/vectors.json`) are
asserted against both, as `pacing/vectors.json` is today:

| Severity  | When (first match)                                                    | Colour | Word (terminals, assistive text) |
| --------- | --------------------------------------------------------------------- | ------ | -------------------------------- |
| `limited` | `status` is `limited`, or `used_percent >= 100` (the `depleted` rule) | red    | `full` / "limit reached"         |
| `near`    | `used_percent >= 90`                                                  | red    | "near limit"                     |
| `high`    | `used_percent >= 75`, or the provider's `status` is `warning`         | amber  | "high"                           |
| `ok`      | `used_percent < 75`                                                   | green  | "ok"                             |
| `unknown` | no share (MiniMax's Token Plan, AL-AREQ9) and not limited             | none   | "?"                              |

The thresholds are the scheduler's own: `HIGH_USAGE_PERCENT` (75) and
`NEAR_LIMIT_PERCENT` (90) in `crates/ah-account-limits/src/schedule.rs`.
Rule 2 of the [adaptive interval](#refresh-scheduler) already reads the
account more often from those points, so the colour changes where the
scheduler starts watching more closely. A provider's own `warning` status
(Anthropic's `allowed_warning`) is at least amber, and `limited` is always
red, so the colour never contradicts the status word of the row detail's
meter (`statusTone`). These thresholds are Open Question 27's Option A, which is open. The thresholds are constants, not configuration, so every surface
and device gives a reading the same colour.

**Where the pace goes when the bar goes.** Pace is a rate and severity is
an amount, so the cell's one colour is the severity's, and the pace is said
in words. What carries the pace today, and where it goes:

| Surface                 | Carries the pace today                                                                                                                                                                          | With AL54                                                                                                             |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| WebUI                   | the fill's colour (`PACE_FILL`), the ideal-burn marker, the ETA line under the bar, the hover and accessible text ("ideal burn 55% by now (under ideal burn)"), the detail's `0.40× ideal pace` | the pace word after the number (`42% under`), new to the WebUI; the ETA line, the hover text and the detail unchanged |
| TUI                     | the bar's tone, the `│` marker, the pace word after the bar, the ETA line, the detail's pace                                                                                                    | the pace word after the number; the ETA line and the detail unchanged                                                 |
| `ah account-limits`     | the pace word (`42% under`); it draws no bar                                                                                                                                                    | unchanged                                                                                                             |
| `ah credentials status` | nothing: `72% ↺1h12m` has no pace                                                                                                                                                               | unchanged: no pace                                                                                                    |

So no pace information vanishes silently. Only the marker's graphic is
dropped: the ideal share it drew stays in words, in the WebUI's hover and
accessible text and in both row details. The fill's pace colour is
replaced by the number's severity colour, and the pace word has no colour.
`PACE_FILL`, the WebUI's meter and the TUI's pace-to-tone mapping
(`bar_view`) are retired. The ETA (`limit in ~1h40m`, amber when the limit
comes before the reset) keeps its own colour, as today. The orders (the 5h
underutilization score, AL45's depleted groups) do not change.

**The cell, per surface.**

- **WebUI.** The cell's first line is the number, `42%`, in tabular figures
  and the severity's text colour (bold for `limited`), then the pace word
  (`under`, `over`, `full`) in the secondary text colour. Under it is the
  ETA, as today. There is no meter, no marker, no track and no toggle: the
  `role="meter"` element, its fill and its marker leave `LimitBar`, and the
  cell narrows from the bar's fixed `w-28` to its text. At the narrowest
  layout the ETA takes its short form; the number and the word never go.
  `LimitBarModel` gains `severity` and keeps `percentLabel`, which is now
  printed, and `pace`, which is now the printed word. The cell's
  accessible name and hover read "5h limit 42% used, ok; under ideal burn
  (ideal 55% by now)". The row detail's per-window meters (`Meter`) lose
  their bar (`TONE_BAR`) as well, so the page draws no usage bar anywhere.
  Each already prints its share, its status word and its raw numbers, and
  those stay; the share takes the severity colour there too.
- **TUI.** The cell is `42%` in the severity's tone, then the pace word in
  the normal tone, with the ETA on the row's second line as today. The
  eighth-block track and the `│` marker are no longer drawn. The layout
  loses its bar step: `Layout` drops its `bar` width, and the collapse
  order becomes Data's source, Data, the provider and plan line, then the
  ETAs' compact form. A usage column is as wide as its widest cell:
  `100% full` (9 cells), `42% under` (9), `reset at 14:05` (14, AL51),
  `no 5h cap` (9, AL48). That is never wider than today's bar and word
  (16 cells, 12 at the six-cell bar), so at 70 columns every row still
  keeps its account, both numbers with their pace words, both resets and
  the bankable count, and fewer account ids are cut with `…`. The cells
  freed may let a narrow terminal keep a column that today's layout
  drops; the re-recorded 70-column frame states which.
- **`ah account-limits`.** The cell stays `42% under`. On a colour terminal
  the number takes the severity colour.
- **`ah credentials status`.** The cell stays `72% ↺1h12m`. On a colour
  terminal the number takes the severity colour. The OTHER column's shares
  (`opus 88% ↺3d4h`, `2 windows ≤35%`) take it too.

**Golden frames.** Every account-limits frame of the TUI's tests is
re-recorded, and each changes in its usage cells and column widths only:
`account_limits_page__al43_dense_table_70`, `…_100` and `…_160`,
`…_al43_fallback_detail_100`, `…_al48_no_five_hour_cap_100` and
`…_al51_rolled_over_100`. Their `reset at 11:50` and `no 5h cap` cells keep
their text. AL54 adds `…_al54_numbers_100`, `…_al54_numbers_70` and
`…_al54_no_color_100`.

**Cells that are not a share** keep their text and take no severity
colour:

- AL51's rolled-over cell (`reset at 14:05`), which has no share, so there
  is nothing to grade; its presumed 0 is never coloured green;
- AL48's "No 5h cap" (`no 5h cap`);
- "no data yet" (`—`) and a missing window (`-`);
- a credits balance;
- the MiniMax `?`.

A held window (`limited`, reset ahead) is red: `100%`, or `limited` when the
provider stated no share.

**Accessibility.**

- _Colour is never the only signal_ (WCAG 2.2 SC 1.4.1). The number says
  the amount, and the band is in words: in the accessible name and hover on
  the WebUI, and in the pace word on the terminals, where `full` marks
  `limited`.
- _Contrast_ (WCAG 2.2 SC 1.4.3, 4.5:1 for text). The status tokens of
  `webui/app/src/app.css` pass in the dark theme (on `--surface-card`
  `#0a101f`: success 10.9:1, warning 12.4:1, error 7.1:1). In the light
  theme they fail as text (on `--surface-card` `#f3f3f3`:
  `--status-success` `#16a34a` 3.0:1, `--status-warning` `#ca8a04` 2.7:1,
  `--status-error` `#dc2626` 4.4:1). The numbers therefore use new text
  tokens, `--status-success-text`, `--status-warning-text` and
  `--status-error-text`. In the light theme they are `#166534` (6.4:1),
  `#854d0e` (6.2:1) and `#b91c1c` (5.8:1); in the dark theme they are the
  existing values. With no bar, the number is the only rendering of the
  amount, so it is held to the text contrast.
- _A terminal without colour._ The TUI draws `high`, `near` and `limited`
  with modifiers as well as colour: `high` plain, `near` bold, `limited`
  bold and underlined, with its `full` word. Under `NO_COLOR` (any
  non-empty value, <https://no-color.org/>), and in a terminal that reports
  no colour, the TUI draws modifiers only. The TUI does not read `NO_COLOR`
  today; AL54 adds it to the theme it builds.
- _`ah credentials status` and `ah account-limits`._ They colour only when
  stdout is a terminal and `NO_COLOR` is unset or empty. Off a terminal
  (a pipe, a file) or under `NO_COLOR`, the output is byte-for-byte today's.
  `--json` is unchanged: severity is derived by each client, like the pace,
  and is not added to the wire.

#### One adaptive layout (operator principle, 2026-11-02)

The operator's principle, recorded with the AL44 addendum: there is **one** layout, the AL44
dense table above, and it **adapts** to the data available (the hub's view or a local copy;
fresh, stale or missing readings). There is no old layout beside a new one, no card list, and no
page that drops the table for a message. The operator had seen an "old layout" only through a
stale deploy; the code had one layout component then too, and this subsection pins it.

What the layout is, in every state below: the toolbar (Sort, Provider and State filters,
"Refresh all", the live indicator), the view line region (one `role="status"` element), and at
least one dense table with the six column headers in their order (Account, 5h limit, Weekly
limit, Resets in, Resets, Data). Each account is one row of a table: its provider icon badge,
the 5-hour and weekly bars with the ideal-burn marker and the ETA line under each (no printed
percentage), the compact reset times with the friendly clock time on hover, the Resets count and
the Data cell; its detail is the accordion under it. **Only these may change between states**:
the view line's words and whether it is a warning banner, the AL16 sync line under it, the error
banner above the dashboard, the cells' contents, and the table body's **placeholder**: one row
spanning every column, under the same headers, in the rows' place. The view model names the
placeholder (`DashboardModel.placeholder`: `loading`, `unavailable`, `empty`, `filtered`, or
`null` when there are rows); the component never chooses another structure from the data. The
placeholder's words are a `role="status"` region inside its cell (the cell keeps its table
semantics), so a change of kind, loading to empty for one, is announced in place.

| State                                         | What adapts                                                                                                                                                                                                                                                                                                                                                                                           |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Hub view (`view.origin: hub`)                 | The view line, quiet: "Fleet view from hub hub-a · live" ([The view line](#webui-dashboard)).                                                                                                                                                                                                                                                                                                         |
| `local_fallback`                              | The view line becomes the warning banner (border, background, ⚠ and the words): "Hub hub-a unreachable since 13:02; showing this device's local copy as of 12:58", or the own-device form. Rows the copy lacks are absent; the table stays.                                                                                                                                                          |
| `local_only`                                  | The view line, quiet: "This device's data only (no hub configured)".                                                                                                                                                                                                                                                                                                                                  |
| `local`, and no `view` (a daemon before AL40) | The view line is a banner: the copy asked for, or "Showing this device's local copy; this daemon does not report a hub view"; without a `view` the AL16 sync line stays under it.                                                                                                                                                                                                                     |
| Fresh, stale, rolled over                     | The Data cell: the freshness word and dot (stale amber, held red, "reset since" grey) with the age and source. A rolled-over window's 5h or Weekly cell is its reset time, "reset at 14:05", with no bar, marker, share or ETA, and its detail "reset 14:05 — not observed since" with no share (AL51, Open Question 23 Option B).                                                                    |
| No reading yet                                | The same row: each bar cell a dash named "No 5h limit window reported" / "No weekly limit window reported" (hover and assistive text), the reset cell a dash named "No reset time reported", the Resets dash of its kind, the Data cell "no data"; the detail says "No limit observed yet".                                                                                                           |
| An empty list                                 | The table body's `empty` placeholder: "No accounts yet", with the hint to add an account on the Credentials page. The headers, toolbar and view line stay.                                                                                                                                                                                                                                            |
| Every account filtered out                    | The `filtered` placeholder, "No account matches these filters.", in the one flat table (also in the "By provider" order, which has no group to draw).                                                                                                                                                                                                                                                 |
| Loading (no answer yet)                       | The `loading` placeholder, "Loading account limits…". The view line region is drawn empty and quiet (origin `pending`: before the daemon answers, saying "local copy" would be a guess); "Refresh all" stays in place, `aria-disabled` (focusable, but a click or a key sends nothing) until a list is read.                                                                                          |
| Error / daemon unreachable                    | Before any list: the error banner (`role="alert"`, "Could not read the account limits: …") above the dashboard, and the `unavailable` placeholder ("No account limits to show yet", "The list could not be read; the page keeps trying"), for as long as that error stands (a stream event without a list does not turn it back into `loading`). After a list: the banner above the last list's rows. |
| An older server                               | Without `pacing`, `limit_eta` or `created_at_ms` (or `credential_summary`, `reset_credits`, `subscription`), every cell is evaluated from `windows` as before; an ETA the window cannot give (no share, reset or length) is an empty line named "No ETA" with a hover sentence. Never a throw.                                                                                                        |
| No 5-hour limit (AL48)                        | The 5h cell of that row: the text "No 5h cap", named "No 5-hour limit: verified account; the weekly limit is the only one" (hover and assistive text), with no bar, marker, percentage or ETA; the Resets-in cell's 5-hour side a dash; the pace and order on the weekly window ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)). The columns are the same. |
| A single account                              | One row; nothing else changes (no "N of M" count, as with every unfiltered list).                                                                                                                                                                                                                                                                                                                     |
| Narrow screens                                | The responsive collapse of "Dense table" only, in CSS: the Data column's source, then the Data column (its dot moves into the Account cell), then the agent and plan line. The DOM is the same at every width; the table scrolls sideways inside its frame on the narrowest screens.                                                                                                                  |

The **sign-in notice** is not a data state: without a signed-in window there is no data to adapt
to, and the notice replaces the dashboard (§ WebUI dashboard, "Sign-in notice"; WebUI-PRD's
proposed sign-in gate removes it).

**The other surfaces follow the same rule.** The `ah tui` limits page (AL43) draws its header
line and the column headers in every state and puts "Reading the account limits…", "The account
limits could not be read: …" or "No accounts." in the body's place (`view_model::project`'s
`notice`). `ah account-limits`'s dense table prints its header line for a list without accounts
too, with "No accounts." under it (`dense_table::render`; before this addendum it printed the
line alone); its narrower forms are the collapse order, not other layouts. `ah credentials
status` keeps its own table, as Open Question 22's decision (2026-11-04) keeps it. The
Electron app renders no limits itself: its window loads this page, and its notifier
(`account-limits-notifications.ts`) draws nothing.

Verified by `webui/app/src/__tests__/account-limits-one-layout.test.tsx` (the state matrix over
the real route and over the component, contract-typed fixtures), the view model's placeholder
tests, the e2e spec's `expectOneLayout` (the hub's view, its fallback and an empty profile),
`dense_table`'s `test_al44_an_empty_list_keeps_the_header_line`, and the TUI's
`tui_al44_the_column_headers_stay_in_every_empty_state`.

#### As implemented (AL41)

The view model (`account-limits-vm.ts`) words the view (`toViewLine`), follows the stream's `view`
(`applyView`), another device's refreshes (`applyDeviceStatus`) and the hub's acknowledgement of a
manual refresh (`applyRefreshPushed`); the page renders the line in one `role="status"` region
above the table, which a `view` event updates in place. Where the text above left a choice open,
it was made so:

- **The lines.** `hub`: "Fleet view from hub hub-a · live" (or "· updating every 60 s" while the
  page polls; "Fleet view from this hub" for a WebUI the hub serves, whose answers name no catalog
  entry), a quiet line. `local_only`: "This device's data only (no hub configured)", a quiet line.
  `local_fallback`: a warning banner (border, background, a warning glyph and the words)
  naming what failed, from the reason's vocabulary only ("unreachable", "not answering",
  "refused this device's credential", "unavailable (server error)", "does not serve account
  limits", and "could not be read" for a reason this page does not know), the outage's start and
  the copy's time in the friendly time format; a refused credential adds "Check its
  [servers.hub-a] entry, or run ah login --server hub-a". `local`: "Showing this device's local
  copy as of 12:58, as asked; not hub hub-a's fleet view", also a banner. An origin this page does
  not know is a banner that says only that it is not the hub's view.
- **The own-device line names the copy's time, not the bound.** The `view` object carries no
  `fallback-max-age`, so the WebUI cannot say "older than 24 h": it says "showing this device's
  own readings only (the fleet copy, as of Tue 12:58, is too old to show)", or "(this device
  has no fleet copy)" when the copy never merged the hub's rows. The CLI, which reads the setting,
  keeps the bound in its line.
- **An answer without `view`** (a daemon older than AL40) reads as `local` and is a banner,
  "Showing this device's local copy; this daemon does not report a hub view"; the AL16 sync line
  stays under it as before. Under a `view`, the AL16 line is shown only while `sync_status` is
  `unreachable` ("This device's readings have not reached hub hub-a since 13:02", with "(it
  refused this device's credential)" for a refused device identity) or `connected` with
  `hub_partial` ("Hub hub-a does not store credential expiry or refresh state; update it").
- **`device_status_updated`** names accounts only, so the page re-reads each named account
  (`GET /account-limits/{account_id}`) and takes its collectors, "Refreshing…" mark, last refresh
  and last fallback; windows and facts keep following their own events. An event naming more than
  8 accounts, one the page does not list, or a failed re-read re-reads the list instead. One
  re-read is in flight at a time: the events that arrive meanwhile (a hub sends one per accepted
  push of every device) are re-read together once it ends, so a burst costs two rounds and an
  older answer never lands after a newer one. A refresh
  this page saw start on this daemon keeps its mark until its own `refresh_finished`, even when the
  re-read (the hub's view, which hears of it on the next push) lacks it.
- **The device.** The contract carries device ids, not device names, so the refresh lines and the
  "Refreshing…" mark name the device by its `device_id` ("Last refresh 2m ago on <device_id> via
  provider API"), whenever the server sends one (from AL39).
- **The Refresh outcome under the hub's view.** A refresh that read the account says "Refreshed
  from the provider API (2 windows) on this device; sending it to the hub…" until `refresh_pushed`,
  then "…; the hub has it" (`acked: true`) or "… on this device; the hub has not acknowledged it
  yet" (`acked: false`), and gives up after 120 s as a refresh does ("the hub has not confirmed it
  yet"). A refresh that read nothing, any refresh while the page shows a local copy, and any
  refresh on a WebUI the hub serves itself (its `view` names no hub, and it pushes nowhere) does
  not wait.
- **Electron.** The notifier records the origin of the data (`view.origin`, `local` without one).
  A `view` event that changes it, or a `snapshot` whose own `view` names another origin than the
  data so far (a relayed subscriber's first snapshot comes from a list read, which may precede the
  `view` event), makes that snapshot a baseline. The first snapshot of every new connection is a
  baseline too (the feed's `onOpen`), as § Electron app says of a reconnect; before AL41 a
  reconnected stream's snapshot was compared with the readings before the drop and could notify.
- **The WebUI e2e's hub.** `webui/e2e-tests/start-servers.sh` starts the page's mock daemon with
  the daemon's relay, configured from a hub file (`--account-limits-hub-config`,
  `mock_account_limits::file_hub_relay_setup`) that the spec writes once it has started a hub: a
  second `mock_server` process with named API keys (`--named-api-keys-file`), which relays nothing
  and is therefore a hub. The harness runs no sync worker, so the e2e's fallback is the own-device
  copy.

#### Plans and subscriptions

Milestone AL31. `plan_tier` is the free-form plan string an account's credential facts state. It
cannot say which subscription family a plan belongs to or whether the tier is one Agent Harbor
knows. Each account (and each `credentials_updated` event) therefore also carries `subscription`,
the plan as the subscription model ([Subscription-Model.md](Subscription-Model.md)) reads it.
`plan_tier` stays for older clients.

- **`family`**: the subscription family of the account's limit provider
  (`ah_subscriptions::account_plan`): `xai` → `grok`, `cursor` → `cursor`, `google-code-assist` →
  `google`, `moonshot` → `moonshot`, `zai` → `zai`, `minimax` → `minimax`. A provider billed per
  token (an API key) has no subscription and no `subscription` object.
- **`tier`**: the tier's canonical id in the model's vocabulary (`x.premium_plus`,
  `SuperGrok Heavy`) when it is known; clients map it to a display name.
- **`raw_tier`**: the plan exactly as stated, kept even when unknown. An unknown tier is shown
  verbatim and marked "unrecognized", never dropped.
- **`surfaces`**: the surfaces one subscription entitles (one universal-X subscription backing
  both Grok and Cursor). It is empty until the Grok subscriptions adapter (Subscription-Model SM2)
  reads them from `/rest/subscriptions`; the WebUI then shows the shared subscription on each
  surface's row.

The dashboard row shows `Family · Tier` in place of the bare plan string when the view is present.

#### Upgrade and re-authentication guidance

Milestone AL30. The signals that an account needs the user (a refused credential, a collector's
drift, a provider with no limit source) reach the user as one plain note on the account's row,
not only as the detail's operator notes (`collectorNote`). The view model's `accountGuidance`
picks at most one, most urgent first:

1. **Re-authenticate** (`reauth`, error tone): the account's `signed_in` is `invalid` or
   `signed_out`, or a collector's last outcome is `invalid` or `signed_out` (401/403, revoked,
   expired). The note names the account and the command that fixes it: `ah credentials reauth
<name>`, or for a coding-plan key (Kimi, Z.ai, MiniMax) `ah accounts add <provider> --label
<name> --replace` with a link to the provider's key dashboard
   ([Account-Onboarding.md](Account-Onboarding.md)).
2. **Update Agent Harbor** (`update`, warning tone): a collector's last outcome is `drift`. The note
   says the provider changed how it reports usage and that the readings shown are the last ones
   this version understood (AL-AREQ9).
3. **No usage limits** (`no_source`, info tone): the limit provider is `unknown`, so the row
   explains instead of showing a bare id. A known provider without a source (a Gemini API key)
   gets no note.

The note augments the row and never replaces its readings. It is dismissible per viewer: the
dismissal is kept in the browser's storage per account and kind, so a different problem on the
same account shows again, and the page works without storage. A known-good account shows none.

### Electron app

Serves: AL-AREQ4.

The Electron app loads the WebUI from its `ah webui` subprocess
(`electron-app/src/main/ah-webui-subprocess.ts`, `index.ts`). It therefore
shows the dashboard route with no separate rendering, from AL5 on.

The data must reach that window authenticated. The existing `AhUiToken`
header injection (`session.webRequest.onBeforeSendHeaders` for the GUI
window's own web contents, in `electron-app/src/main/daemon-ui-token.ts`)
is filtered to `DATA_ENDPOINT_PATH_PREFIXES`, which lists only
`/api/v1/chat-history` today. AL5 adds `/api/v1/account-limits` to that
list, so the list and its SSE stream carry the GUI token in the desktop
app too. Without it the Electron window would show the sign-in notice.

AL21 adds the entry points and the notifications:

- **Menu entries.** The application menu's View menu starts with "Account
  limits" (`electron-app/src/main/menu.ts`, item id `account-limits`), which
  shows the main window on `/portal/account-limits`. The tray belongs to the
  Tier-1 launcher (`ah-background`), whose menu has "Account limits" above
  "Open Agent Harbor" (`crates/ah-background/src/tray.rs`). It opens the
  deep link `agent-harbor://account-limits`, which the app routes to the
  same page ([Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)). Where
  no application handles the scheme (a development build), it opens the
  app as "Open Agent Harbor" does.
- **Notifications.** They are optional and off by default. Two settings in
  the `gui` section of the app's settings store control them
  ([Agent-Harbor-GUI.md](Agent-Harbor-GUI.md) § Configuration Options):
  `gui.accountLimitsNotifications` turns them on, and `gui.pinnedAccounts`
  lists the pinned accounts by `account_id`. While both are set and the app
  holds its GUI token, the main process reads
  `GET /api/v1/account-limits/events` with that token. The token never
  enters a renderer. The decision is
  `electron-app/src/main/account-limits-notifications.ts`:
  - "Available again": the account's availability goes from limited
    (`at`, or `unknown` with `limited_reset_unknown`) to `now`. A reading
    that says nothing about the limit (signed out, stale) does not reset
    "limited".
  - "Near its limit": a window's `used_percent` goes from below 90 % to
    90 % or above. A credits balance never counts, and a rolled-over window
    reads 0 % and re-arms.
  - The first reading of an account or a window is a baseline, so starting
    the app, reconnecting the stream or pinning an account does not notify.
  - Only pinned accounts are notified, at most once per account, kind and
    window every 30 minutes, so a flapping account does not repeat it.
  - A notification names the account by its display name (`name`) and the
    window by its kind (`Weekly`). It carries no token, device id, scope or
    measured percentage. Clicking it opens the dashboard on that account
    (`#<account_id>`).

  The notifications are an Electron feature, so they fire only while the
  app runs. Tier 1, which is always resident, does not read the stream.

⚠ **On the hub view (AL41).** The window shows the WebUI, so it shows the
hub's view and the view line with no Electron code. The notifications read
the daemon's stream, which relays the hub's from AL40, so a pinned account
that reaches its limit on an executor or another workstation notifies on
this desktop too. A `view` event that changes the origin (the hub lost, or
back) is followed by a fresh `snapshot`, which is a baseline, like a
reconnect: switching between the hub's view and the local copy never
notifies. The token rule is unchanged: the main process holds only the
daemon's GUI token; the hub's credential stays in the daemon.

⚠ **The deep link and the top bar (AL46).** The operator found on
2026-11-02 that opening `agent-harbor://account-limits` with the app closed
brought the app up on the tasks view, and that the tasks view's top bar had
no way to the page. The route itself is the AL21 one and is specified,
with its validation, in
[Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md) § "URL shapes" and
§ "Delivery in the Electron app (AL46)":

- **Running app.** The link (a second instance's argv on Windows and Linux,
  `open-url` on macOS) restores, shows and focuses the main window and
  loads `/portal/account-limits` on the app's own WebUI origin. With the app
  running but its window closed (macOS), the window is created first.
- **App not running.** The operating system launches the app with the link
  (on the command line on Windows and Linux, as `open-url` before the app is
  ready on macOS). The route waits for the window's first WebUI page and
  then loads, so the app comes up on the dashboard and not on the tasks
  view.
- **Unknown or malformed links** open nothing: the window comes forward on
  the view it shows (the tasks view at a launch), as before AL46. Only
  `account-limits` with no path, query or fragment is accepted; there is no
  `?account=` parameter (a notification's click marks an account with
  `#<account_id>`, which only the app itself produces).
- **The top bar.** The tasks view's top bar (`Navbar`, the primary
  navigation) has a "Portal" group of links beside Analytics and Settings,
  holding "Account limits" (`/portal/account-limits`). Each link has an
  accessible name that does not depend on its label, which hides on narrow
  screens. The group is data: the nav registry's `getHomePortalNavItems`
  picks the listed pages from the portal navigation's own items (name, icon
  and capability gates), so a further portal page is one more `href` in its
  list (the follow-up that links every portal page from the home screen
  extends it). The portal's own side navigation has had the entry since
  AL5, and the application menu since AL21.

The generic `agent-harbor://portal/<page>` form, the `surface=app|tui`
parameter and the TUI focus are the proposed design in
[Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md) § "Portal pages and
target surfaces", owned by the credential campaign; AL46 implements none of
it, and that design keeps `account-limits` as an alias of
`portal/account-limits` (its decision L3).

#### As implemented (AL46)

- `electron-app/src/main/deep-link-navigation.ts`: `DeepLinkNavigator`
  decides when and where a route loads (waits before `ready`, creates a
  missing window, waits for the first WebUI page, loads on the origin of the
  WebUI the app loaded, the newest waiting route wins); `isSafeWebuiRoute`
  refuses a route that is not one absolute path (`//`, a backslash,
  whitespace, a control character, a `.` or `..` segment, plain or
  percent-encoded); `findDeepLinkInArgv` takes the first
  argument that starts with the scheme. `index.ts` sends the launch argv,
  `second-instance` and `open-url` through it, and the menu entry and
  notification and feedback clicks too. The `second-instance` listener is
  registered in test mode as well (the lock is still not taken there), so
  the Electron test can deliver a second instance's argv.
- `webui/app/src/lib/nav-registry.ts`: `getHomePortalNavItems` over
  `HOME_PORTAL_HREFS` (`['/portal/account-limits']`);
  `webui/app/src/components/layout/Navbar.tsx` renders them as the "Portal"
  group (`role="group"`, test ids `nav-portal-<page>`).
- Tests: `electron-app/src/main/__tests__/deep-link-navigation.test.ts`,
  `webui/app/src/components/layout/__tests__/Navbar-account-limits.test.tsx`,
  `webui/app/src/lib/__tests__/nav-registry.test.ts` and the "Account limits deep link (AL46)" tests of
  `electron-app/tests/account-limits.spec.ts` (before the fix, the launch
  test landed on `/`).

⚠ **Every portal page from the home screen (AL47).** The operator found on
2026-11-02 that the account limits page and the other portal pages were not
discoverable from the app's home screen. The top bar's "Portal" group now
holds, beside the pinned "Account limits" link, a "Portal pages" menu that
lists every portal page the portal's side navigation shows for the
deployment, derived from the same nav registry entries (no hand-kept list),
with keyboard and screen-reader support. The rules (gating, the single
registry and its completeness test, presentation, keyboard) are app-wide and
live in [WebUI-PRD.md § Portal navigation from the home screen](WebUI-PRD.md#portal-navigation-from-the-home-screen)
and [Agent-Harbor-GUI.md § App Navigation](Agent-Harbor-GUI.md#app-navigation).
This is portal-wide navigation done in this campaign at the operator's
request; the operator decided on 2026-11-04 that it stays in this campaign.

### TUI limits page

⚠ Implemented (AL43, operator decision of 2026-10-30); the side-by-side
check against the WebUI on the operator's terminal is pending. Serves:
AL-AREQ1, AL-AREQ4, AL-AREQ5.

The `ah tui` dashboard ([TUI-PRD.md](TUI-PRD.md)) has a native page for
the account limits, with live data from the hub. It is a page of
`ah tui dashboard`, not a separate command. AL35 started it (the view
module `ah_tui::account_limits` and its `AccountLimitsApi` seam); AL43 made
it reachable, implemented its `AccountLimitsApi` over the hub-view reader
and added what follows (see [As implemented (AL43)](#as-implemented-al43)).

- **Reaching it.** A header button "Limits" and a new action
  `keys:open-account-limits` ([TUI-Keyboard-Shortcuts.md](TUI-Keyboard-Shortcuts.md);
  default `F7`, which no draft text area consumes).
  `keys:dismiss-overlay` returns to the task feed.
- **Data.** The page reads the hub through the hub-view reader
  ([Pull](#pull-every-display-surface-from-the-hub)), directly, with the
  catalog entry's credential: the hub that
  `credentials.account-limits.sync-server` names. It reads the list once
  and then follows the hub's `GET /api/v1/account-limits/events`, applying `window_updated`,
  `credentials_updated`, `device_status_updated` and `view` in place, as the
  WebUI does. Reconnects use the reader's backoff. It never asks for a
  refresh.
- **No 5-hour limit (AL48).** The 5h column of an account whose 5-hour
  limit is absent draws `no 5h cap` in place of the bar
  ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
- **Columns and order.** The WebUI dense table's columns, in its order, and
  the same rules ([WebUI dashboard](#webui-dashboard), "Dense table"):
  Account (with the agent and, when known, the plan), 5h limit, Weekly
  limit, Resets in, Resets (the bankable resets, AL44's name), Data. The
  default order is the
  [5-hour underutilization score](#pacing-and-the-underutilization-score)
  through the same `ah_account_limits::pacing` code the REST server uses,
  evaluated at each redraw; a sort key cycles through the WebUI's other
  orders, and the choice is kept with the TUI's other per-user state.
- **Bars in a terminal.** A 5h or Weekly cell is a bar of eighth-block
  characters with the ideal-burn marker drawn as `│` at `expected_pct` and
  a word after it (`under`, `over`, `full`), always, not only when the
  colors are unavailable; the ETA to the limit (AL44) is under the bar. Like
  the WebUI since AL44, no percentage is printed in a row; the row detail
  has them. Color always comes with a word or a glyph. A rolled-over window
  (AL51) draws `reset at 14:05` in place of the bar, with no marker, word or
  ETA, and its detail line `reset 14:05 — not observed since`.
- **Narrow terminals.** The columns drop in the WebUI's collapse order,
  least important first (the Data column's source, then the Data column,
  then the provider and plan), and the bars, reset times and the bankable
  count stay.
- **Row detail.** Enter opens the selected row's detail below it (one open
  at a time, as the accordion): every window with its status and absolute
  reset, the raw numbers, the pace, the banked resets, the availability,
  every device's collector state and last refresh, and the credential
  badges.
- **Clock.** A one-second tick redraws the countdowns and re-evaluates the
  pacing; it does not re-read the hub.
- **The fallback mark.** The page's header line is the view line of
  [The local fallback copy](#the-local-fallback-copy): "Fleet view from hub
  hub-a · live", or, in the warning style and with the words, "Hub hub-a
  unreachable since 13:02; showing this device's local copy as of 12:58".
  A `view` change redraws it at once. With no hub configured it reads
  "This device's data only (no hub configured)".
- **No secret.** The page renders the contract types through a view model
  that has no field for a token, cookie or seed, and its rendered frames
  are scanned for seeded secrets in its tests.

#### As implemented (AL43)

The page is `ah_tui::account_limits`, in the TUI's MVVM layers
([TUI-Testing-Architecture.md](TUI-Testing-Architecture.md)): the data seam
`AccountLimitsApi` (the list, one account, the stream), the Model
(`model::AccountLimitsPageModel`, changed only by messages), the ViewModel
(`view_model::project`, every cell in words) and the View
(`view::render_page`). The dense table's rules are shared with
`ah account-limits` through `ah_account_limits_hub::dense` (the order, the
bar's reading of the marker, the ETA's words, the reset, bankable-reset and
freshness cells), so the two terminal surfaces cannot disagree about one
account. Where the text above left a choice open, it was made so:

- **The reader.** `ah tui` builds the reader `ah account-limits` uses with
  no option (`ah_cli::credentials::hub_view::display_reader`): the hub with
  the process's own catalog credential, the CLI's local copy as the marked
  fallback (a running daemon's `?view=local`, else the database read-only;
  never a daemon started), and with no hub configured the local copy marked
  `local_only`. The dashboard holds it as an `AccountLimitsSource`; a
  configuration that cannot be read leaves the dashboard without one (no
  button, the key unbound; logged).
- **The header button.** The dashboard has no header row beyond the logo,
  so "Limits F7" sits in its top-right corner, on the row of the draft
  card's tab, and is drawn only when the dashboard has a source.
  `keys:open-account-limits` (default `F7`) opens the page from any focus;
  while it is open the page takes every key: `keys:dismiss-overlay` (or `q`)
  closes it and stops its feed.
- **Data.** The page's feed reads the list once, then follows the reader's
  stream; a `device_status_updated` re-reads the accounts it names (more
  than eight, or a failed re-read, re-reads the list), and an event naming
  an account the page does not hold re-reads the list, as the WebUI does.
  The header says "· connecting" until the stream's first frame, then
  "· live". The page has no refresh key (AL35's `R` is gone).
- **Columns.** Each account is two lines, as the WebUI's row: the account
  id, the bars with their words, the 5-hour reset (`5h 2h14m`), the
  bankable resets and Data on the first; the provider and plan
  (`anthropic · max`), the ETA under each bar (`limit in ~1h40m`,
  `ok until reset`, `limited`, `idle`) and the weekly reset (`wk 3d6h`) on the
  second. A rolled-over window reads `reset` beside an empty bar (its
  presumed 0 % is in the detail; from AL51 the cell reads `reset at 14:05` with no bar, Open
  Question 23 being decided), a
  share the provider did not state `?`, an account with no reading yet `—`.
- **Narrow terminals.** After Data's source, Data, and the provider and
  plan line, the bars shorten to six cells and the ETAs take their compact
  form (`limit ~1h40m`, `ok`); an account id that still does not fit is cut
  with `…`. At 70 columns every row keeps its account, both bars with their
  words, both resets and the bankable count.
- **Sort.** `s` cycles the WebUI's six orders (5h underutilization,
  nearest reset, alphabetical, account age, soonest available, by
  provider), each evaluated at the page's clock. The choice is kept in
  `tui-state.toml` in the Agent Harbor configuration directory (`$AH_HOME`
  first), `[account-limits] sort = "<the WebUI's value>"`, a file the TUI
  owns and rewrites whole; an unknown value reads as the default.
- **Row detail.** Every window (account-wide first) with its share, status,
  raw numbers, absolute reset and countdown, freshness, source and device;
  the 5-hour pace; the banked resets; the availability; the signed-in
  state; every device's collector, the refresh in flight and the last
  refresh with their devices; and the credential badges.
- **Credential badges.** Built from fixed vocabularies only: the agent
  credential's kind through `agent_credential_label` (not the served
  label), the soft session's presence and expiry, and the factor kinds
  (`TOTP`, `passkey`, `email`, any other kind `other`). A vault
  credential's id, label or holder, a factor's label and a fact's source
  are never shown.
- **Clock and times.** The page evaluates the rules at the source's time
  (the local clock plus the offset of the last event's `now_ms`, the
  WebUI's `clockOffsetMs`) and redraws once a second from the dashboard's
  tick; clock times are AL44's friendly forms in the terminal's time zone.

### Tests and fixtures

Serves: AL-AREQ1 to AL-AREQ7.

Provider endpoints are replaced by **fixture providers** in
`crates/ah-cred-test-server`, which is the M0 mock of
[Credential-Automation.md](Credential-Automation.md) and gains a
`usage` module. It serves, on loopback:

- `/api/oauth/usage` (Anthropic);
- `/backend-api/wham/usage` (ChatGPT);
- `/v1internal:loadCodeAssist` and `/v1internal:retrieveUserQuota` (Gemini);
- `/copilot_internal/user` (AL14), with Copilot's token exchange
  `/copilot_internal/v2/token` and GitHub's `/login/oauth/access_token`,
  which only count their calls (no collector may call them);
- `/api/v1/key` (OpenRouter, AL14);
- `/user/balance` (DeepSeek);
- `/v1/users/me/balance` (Kimi);
- `/api/monitor/usage/quota/limit` (Z.ai);
- HTML fixture pages for claude.ai Settings > Usage, chatgpt.com and the
  Cursor dashboard, each including a "signed out" variant that redirects to
  a login page, and one fixture per known page variant plus an unknown one
  (AL24);
- inference endpoints that return the Anthropic unified and Codex header
  families on 200 responses, for the proxy tests. They count their calls,
  and every agent-screen test asserts that count is zero (AL-AREQ11). AL25's
  probe tests assert the opposite bound against the same endpoint: exactly
  the probes the bounds allow, each recorded with its `max_tokens` and
  message count (never its content), so a probe that grew is caught.

Since the staleness trigger (AL25) refreshes a stale account with no flag, a
test daemon could otherwise send an invented credential to a real provider:
a `test-support` build of the daemon whose base-URL override names no
loopback fixture calls `http://127.0.0.1:9` (the discard port, where every
call fails to connect) instead of the provider's origin
(`ah_account_limits::api_collectors::TEST_SUPPORT_UNREACHABLE_BASE_URL`).
The gate is compile-time and only a test build has it: `cargo test -p ah-cli`
gets it from that package's dev-dependencies, and the `ah` the test recipes
build for every other package's tests (`just build-rust-test-binaries`) is
built with ah-cli's `account-limits-test-support` feature (AL25 review), so
a harness daemon there never sees the real origins. A release or Nix build
never enables it and calls the providers' origins.

**No test daemon reaches a real provider; enforced at run time, not only
at build time.** The compile-time gate is a property of the binary, and a
test runs whatever `ah` is at its path when it spawns a daemon:
`CARGO_BIN_EXE_ah` names the shared `target/debug/ah`, which a plain
`cargo build -p ah-cli` in the same target directory replaces with a build
that calls the real origins (an AL39 run did exactly that). So every build
also honours `AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY=1`
(`ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV`): each provider
collector whose base URL is not loopback calls the discard port instead, and
the daemon leaves out the agent-screen and browser collectors, which reach
the provider through a program it cannot confine. The variable only takes
calls away from a provider, never redirects a credential, so a shipped
daemon may honour it. Every test daemon harness sets it
(`crates/ah-cli/tests/common/private_daemon.rs`), the fleet harness
(`account_limits_fleet.rs`) fails a device daemon that does not log that it
honours it, and points every base-URL override at a loopback sink that
records each request line, so a test can assert where a stale account's
refresh went.

The agent-screen collector (AL19) has two kinds of fixture. **Screen
fixtures** are terminal snapshots (the emulator's text grid) of each known
variant of each screen, and of an unknown one, with invented values; the
screen parsers are tested on them directly. A **fixture agent**
(`crates/mock-agent`, extended) renders a scripted screen in a
pseudo-terminal, makes its usage call to the fixture provider, and can be
told to show a login screen, an unknown screen, or to send a prompt at
startup; the driver, collection mode and the pacing are tested against it.
Where the real agent binaries are installed (the development shell), a
further test drives each real agent against the fixture provider through
its base-URL override and asserts the same zero inference count. The
fixture agent stands in for the real agents in the required tests because
the real agents are not installed on every runner, and their screens and
startup calls change with each release (external determinism); the
real-agent test is what catches such a change before the operator does.

Each fixture is scriptable through a control endpoint. It can be told to
answer 429 with `Retry-After`, 401, a drifted body or a login redirect, and
it counts calls so that tests can assert pacing. The response bodies are
derived from the source evidence in the provider table, with invented
values. Account names, emails and identifiers are invented (`example.com`,
`work-a`).

**Why mocks are justified here.** Tests must not call real providers. Real
calls would need real accounts (forbidden in CI), would be non-deterministic
(external determinism), and could trigger provider anti-abuse measures on
the operator's accounts (blast radius). Each milestone therefore pairs its
hermetic tests with a **NEEDS-LIVE** step that the operator runs on their
own workstation. Everything else is real: the real daemon database (SQLite
and Postgres), the real `llm-api-proxy` process, the real `ah-rest-server`
(`RestHarness`), the real CLI binary and the real Electron automation host
with Chromium against the fixture pages. Each test file states this in its
header comment, as the
Mocking Policy (`metacraft-dev-guidelines` repository,
`policies/documentation-conventions.md` § "Mocking Policy in Integration Tests") requires.

Time-dependent behavior (the adaptive interval, backoff, rollover,
staleness) is tested through an injected clock. Waiting for real windows to
pass is not feasible (duration reduction).

## Assumptions

- The registry's `(agent, name)` pair names the same account on every device
  of one operator. Vault sync preserves the name
  ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)). Two
  registry names for the same provider account are shown as two accounts.
- Provider usage endpoints keep their current shapes for long enough to be
  worth parsing. Each parser fails with `Drift` rather than guessing when a
  shape changes.
- The self-hosted server runs the same `ah-rest-server` and `ah-local-db`
  code as the daemon (true for the OSS server per
  [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)).

## Open Questions

Each item below needed a decision. The first five are design decisions,
proposed here and open to the developer. The sixth names facts that the
milestones must confirm before their parsers ship. Items 7 to 10 came with
the 2026-10-23 follow-ups ([Collector health](#collector-health) and the
agent-screen collector).

On 2026-11-04 the operator decided items 1, 3 to 5 and 8 to 22 by accepting
what is built, and items 23 and 24 (below each item). Where the built
behaviour differs from the option this spec proposed, the decision says so.
Items 11, 14 and 15 are decided for now as the current behaviour, with
their live confirmation still pending. Item 2 was answered and item 7
decided earlier. Item 6 (facts to confirm) and the capture question of
item 25 stay open. Items 26 to 31 came with AL53 to AL55 (2026-11-05). Items 26 to 30 each have a proposed option and no committed decision yet, shown below each item. Item 31 was decided 2026-11-14 (Option B, with AL55-hub, owned by hub-auth); the 2026-11-21 rework of AL55-hub proposes no forget route, so it becomes moot if that rework is approved. Item 32 is withdrawn with the forget route. Items 33 to 37 came with that rework (2026-11-21) and are open.

1. **Decision Needed (SDS owner): the WebUI cookie on the refresh `POST`s.**
   Should the WebUI cookie be accepted for the two refresh `POST`s?
   - Option A (proposed): yes, only with `Sec-Fetch-Site: same-origin` and
     the `X-AH-Requested-With` header.
   - Option B: the WebUI obtains a short-lived action token over an
     authenticated `GET`.
   - Option C: refresh is not offered in the WebUI, only in the Electron app
     and the CLI.

   Until it is decided, AL11 implements Option A behind the constant
   `OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS` in
   `crates/ah-rest-server/src/data_auth.rs` (`RefreshPostCookieRule`;
   Option C is the other variant, so either decision is a one-line change).

   **Decided (operator, 2026-11-04): Option A, as built.** The WebUI cookie is accepted on the two
   refresh `POST`s only with `Sec-Fetch-Site: same-origin` and
   `X-AH-Requested-With` (`RefreshPostCookieRule::SameOriginWithRequestedWith`).
   The constant keeps its name; its doc comment, which still calls the
   question undecided, is a code follow-up.

2. **Answered (AL12, 2026-10-23): a setup token for `/api/oauth/usage`.**
   The collector never calls the endpoint with a `claude setup-token`
   credential, because Claude Code does not either. In the Claude Code
   2.1.300 client, `fetchUtilization` returns without a request unless the
   credential's scopes include `user:profile`; a `/login` credential is
   granted `user:profile`, `user:inference` and more, while the
   `CLAUDE_CODE_OAUTH_TOKEN` credential is built with the default scopes
   `["user:inference"]`. Whether the server would accept one is therefore
   not tested, deliberately: an unexpected 401 would mark a working
   inference credential invalid. A login whose stored scopes lack
   `user:profile` is not called either, and a `403` from the endpoint is
   recorded as `no_usage_scope` (like an unsupported collector), never as
   `invalid`: such a credential still serves inference. Claude accounts that hold only a setup
   token rely on proxy headers and, later, the browser page; `ah
credentials status --refresh` says so for each such account. Whether the
   agent-screen collector can read them is item 7.
3. **Decision Needed: the `refresh-enabled` default.** It is off here,
   following the existing `credentials.usage-refresh.enabled` and the
   operator's "opt-in". Rank-2 collectors cost no tokens, so the developer
   may prefer it on for the provider-API collectors only, keeping the
   browser opt-in. AL25 (operator, 2026-10-25) answers the part that
   mattered: `auto-refresh`, on by default, refreshes a stale account through
   its quota-free path whether or not `refresh-enabled` is on, so
   `refresh-enabled` now only adds the adaptive cadence for accounts that are
   not stale yet.

   **Decided (operator, 2026-11-04): off, as built** (`AccountLimitsSettings::default`,
   `refresh_enabled: false`).

4. **Decision Needed: which device daemon runs the scheduler.** A server
   never runs it (see [Refresh scheduler](#refresh-scheduler)); the question
   is only which of the operator's device daemons do.
   - Option A (proposed): any device daemon where it is enabled, made safe
     by merged-freshness skipping.
   - Option B: the server hands out a per-account collection lease. This is
     stricter, but it needs the server to be reachable before a device may
     collect.

   **Decided (operator, 2026-11-04): Option A, as built**, with one difference from the
   proposal: the merged-freshness skipping is partial. Every device daemon
   where the scheduler is enabled runs it, and there is no lease. The stale
   turn (AL25) reads the merged store, so a fresh reading another device
   pushed and this one pulled (AL16) keeps it from calling. The scheduled turn
   of `refresh-enabled` skips only on fresh passive observations (rule 5), so
   two devices with `refresh-enabled` on may each refresh one account on their
   own intervals, each within its own per-host cap.

5. **Decision Needed: detecting duplicate accounts.** Should the fact that
   two registry accounts are the same provider account be detected? This
   would use a digest of a stable provider identifier (the Anthropic
   organization id, the ChatGPT account id), computed in the collector and
   stored hashed. It is not specified here, because the digest of an
   email-like identifier is weakly reversible. Two cases produce duplicate
   accounts:
   - two registry names for the same provider account under one agent;
   - one subscription used through two agents. `account_id` is
     `<agent>:<name>`, so a Claude subscription used by Claude Code and by
     another agent that signs in with the same Anthropic OAuth account gets
     two `account_id`s, and the dashboard shows two cards whose windows are
     in fact one. Their observations do not merge, and selection treats
     them as independent capacity.

   Both would be resolved by the same provider-identifier digest, and
   either way the dashboard should at least show that two cards share a
   provider account once that is known.

   **Decided (operator, 2026-11-04): not detected, as built.** No provider identifier
   and no digest of one is collected or stored. Two registry names for one
   provider account, and one subscription used through two agents, are two
   accounts: two cards, separate observations, independent capacity for
   selection. This differs from the text above in one point: nothing shows
   that two cards share a provider account.

6. **Unconfirmed facts that gate parsers.** Each milestone resolves its own
   from a recorded response with the values replaced:
   - live confirmation of the scale of the Anthropic `-utilization`
     headers (a 0-1 fraction according to the Claude Code bundle);
   - the values of the `/api/oauth/usage` layout (AL8 took the layout
     from the Claude Code 2.1.300 bundle; its live step confirms it);
   - the period of the Gemini quota buckets;
   - the Copilot and Cursor endpoints (Copilot's: item 11; AL14 built its
     collector from the community reading, values to be confirmed);
   - the values of OpenRouter's `/api/v1/key` (the layout is documented;
     AL14's live step compares them with the console);
   - the claude.ai and chatgpt.com in-page JSON paths;
   - whether the claude.ai in-page usage JSON or `/api/oauth/usage` answers
     with `limits[]` alone, and with which `kind` values (AL50 reads such a
     body, **U** until its live capture of member names and kinds);
   - the grok.com rate-limits call;
   - the Z.ai quota endpoint, its body and whether it takes the key as
     `Authorization: Bearer` (AL20 built its collector from the community
     CodexBar reading; an unknown shape, a reset beyond its window or an
     answer without a plan window is drift, nothing recorded);
   - the layouts of Claude Code's `/usage` and Gemini CLI's `/stats`
     screens, whether `claude -p /usage` runs without a model call, and
     each agent's startup calls (the collection-mode allow-lists), all
     from AL19's runs.

7. **Decision Needed: a route for Claude setup-token-only accounts.** A
   setup token cannot read `/api/oauth/usage` (item 2), and Claude Code's
   `/usage` reads through the same scope gate, so the agent-screen
   collector most likely cannot read such an account either (see
   [Rank 3, active](#rank-3-active-the-agents-own-usage-screens); AL19's
   live step confirms it).
   - Option A (proposed): accept the gap. Such an account is read from the
     proxy's headers whenever it is used, and from the browser page when it
     has a browser session; the dashboard says "no refresh source" for it
     otherwise, as today.
   - Option B: an opt-in, per-account probe that sends one minimal
     inference request (the smallest model, one output token) and reads
     the unified limit headers of its response. It spends a little model
     quota, so it is an explicit exception to AL-AREQ11 that the operator
     enables per account.
   - Option C: the operator also signs the account in with `/login`, and
     the usage collectors use that credential while agents keep the setup
     token. A login's access token expires within hours and the collectors
     never refresh it, so this works only while an agent on the device
     keeps that login fresh.
   - Option D (to investigate, **U**): a non-inference Messages API call
     whose response may carry the unified headers, such as token counting.
     Whether it carries them, accepts a setup token and is free of rate
     limit cost is unconfirmed; finding out needs one live call.

   AL19 (2026-10-24) changes nothing here: the agent-screen collector does
   not support a setup-token-only account and never starts the agent for
   one. AL19's live step (step 4) reports what `/usage` shows under a setup
   token; until then Option A stands as built.

   **Decided (operator, 2026-10-25): Option B, bounded** (AL25,
   [Staleness-triggered refresh](#staleness-triggered-refresh-and-the-setup-token-probe)).
   The probe is per device class rather than opt-in per account: off
   unattended on a production device, on (hourly at most) on a development
   device, always allowed on an explicit refresh, with a per-account opt-out
   (`probe.exclude-accounts`). Option D (a non-inference call carrying the
   headers) stays open: if a live check finds one, it replaces the probe's
   request and the exception to AL-AREQ11 goes away.

8. **Decision Needed (owner of [Breakage-Ingestion-API.md](Breakage-Ingestion-API.md)):
   reporting a fallback disagreement.** Report contract v1 has no error
   class for "two collection paths read different values", and an
   `agent_output` report may name only a single-segment pattern id, so a
   disagreement cannot be sent today without misusing a class.
   - Option A (proposed): an additive v1 class, `source_disagreement`,
     with `changed_fields` naming the window's logical field (for example
     `weekly.used_percent`) and `observed = out_of_range`, on the exercised
     fallback's surface, with the path rule for each collection path stated
     by that spec. It carries no value and no delta. Deployed server first;
     AL23 reports through it once it is deployed.
   - Option B: disagreements stay local (the collector state and the
     dashboard), and only drift is reported.

   This spec does not edit the Breakage Ingestion API; the class is that
   spec's to add.

   **Decided (operator, 2026-11-04): Option B, as built**, not the proposed
   Option A. Disagreements stay local: the fallback's collector state, the
   dashboard's "disagrees with <primary collector>" after three in a row,
   and a warn-level log line that carries no value. AL23's
   `REPORT_FALLBACK_DISAGREEMENTS` stays `false`, so nothing is reported;
   only drift is.

9. **Decision Needed: the exercise defaults.** Proposed: a ratio of 0 on a
   production device and 0.2 on a development device, at most 12 exercise
   runs per device per day. A development device with 6 accounts on the
   30-minute base interval makes up to about 288 scheduled refreshes a
   day, so it draws up to about 58 exercises, and the daily cap holds it
   at 12; the
   operator may prefer a lower ratio, a per-collector ratio (agent screens
   cost less than the browser), or a higher cap.

   **Decided (operator, 2026-11-04): the proposal, as built**:
   `PRODUCTION_EXERCISE_RATIO` 0, `DEVELOPMENT_EXERCISE_RATIO` 0.2 and
   `DEFAULT_EXERCISES_PER_DAY` 12 (`crates/ah-config-types/src/account_limits.rs`).

10. **Decision Needed: the `agent-screen-enabled` default.** Proposed: off,
    like `browser-enabled`, because it starts agent processes on the device.
    The agent-screen collector spends no model quota and needs no browser
    profile, so the developer may prefer it on whenever `refresh-enabled`
    is on. As built (AL19): off, the proposal; flipping it is a one-line
    change of `AccountLimitsSettings::default`.

    **Decided (operator, 2026-11-04): off, as built.**

11. **Open (AL14): what `/copilot_internal/user` requires.** The endpoint
    is internal; its shape and headers come from the community `copilot-api`,
    which sends VS Code's editor headers (`editor-version`,
    `editor-plugin-version`, a `GitHubCopilotChat/…` user agent) and
    `x-github-api-version: 2025-04-01` with `Authorization: token <GitHub
token>`. The collector sends the stored GitHub token as `Bearer`,
    `Accept: application/json` and an Agent Harbor `User-Agent`, impersonating
    no editor, and **never** exchanges the GitHub token for a short-lived
    Copilot token (`/copilot_internal/v2/token`): this spec does not allow a
    collector to mint a credential, and `/copilot_internal/user` takes the
    GitHub token itself. Unknown until AL14's live step: whether the
    endpoint answers without the editor headers (a 4xx other than 401/403
    would show as a transport error, `status_other`), whether it accepts
    OpenCode's `gho_` token and a Copilot fine-grained PAT, and the shape a
    Copilot Free account gets (`limited_user_quotas` is reported by
    community tools; the parser would answer `Drift` and record nothing).
    Whether a collector may ever perform the exchange is a decision for this
    spec, not made here. **Decided for now (operator, 2026-11-04): the
    current behaviour.** The
    collector sends the stored GitHub token as `Bearer` with
    `Accept: application/json` and an Agent Harbor `User-Agent`, impersonates
    no editor, and never performs the token exchange. The facts above stay
    **U**, and AL14's live step still confirms them.
12. **Decision Needed (AL14): `no_limit_source` and the coverage table.**
    `no_limit_source` is a property of the limit provider
    (`LimitProvider::has_limit_source`), but the coverage table
    (`ah_account_limits::coverage`) decides per agent and credential, and
    finds accounts whose provider has sources and which still have none:
    Antigravity (`retrieveUserQuotaSummary` is unconfirmed and has no
    milestone), and Copilot or OpenRouter accounts whose credential presents
    no bearer. Also, an OpenCode account's row names no limit provider (and
    is `no_limit_source`) until its first window, because the registry does
    not record which provider an OpenCode credential serves.
    - Option A (proposed): serve `no_limit_source` from the coverage
      decision, with the stored credential's shape recorded beside the AL6
      facts so the server needs no credential to decide.
    - Option B: keep the provider-level flag; the CLI's "no refresh source"
      line explains the per-account gap, as today.

    **Decided (operator, 2026-11-04): Option B, as built**, not the proposed
    Option A. `no_limit_source` stays provider-level
    (`LimitProvider::has_limit_source`); the CLI's "no refresh source" line
    explains the per-account gap (AL14's "Weak spots").

13. **Decision Needed (AL-INVALID-FIX): later evidence and a stale
    registry status.** A failed verify sets the registry status to `error`,
    and selection (`selection::score_account`) takes only `active` accounts.
    Later accepted proxy observations override the served `signed_in`
    (§ `account_credential_facts`, "Later evidence overrides a verdict"),
    but not that status, so an account an older build's verify marked
    `error` is shown signed in yet never selected until it is verified
    again.
    - Option A (proposed, current): nothing but `ah credentials verify`
      (and the commands that already write it) changes the registry
      status; the served state and the selection inputs differ until then,
      and the operator re-runs verify.
    - Option B: the daemon resets `error` to `active` when an accepted
      observation newer than the failed verification arrives. That makes
      the proxy a registry writer, needs the registry lock on the
      recording path, and a mis-attributed observation would re-enable a
      refused credential for selection.

    **Decided (operator, 2026-11-04): Option A, as built.**

14. **Open (AL27): the Claude limit-reset members on the wire.** The Claude Code 2.1.300 bundle
    reads `juniper_tide` and `cedar_ember` from the body it requests as
    `/api/oauth/usage?at_wall=1&skip_spend=1` (or `?cedar_ember=1&skip_spend=1`); its
    `ineligible_reason` values include `not_at_wall`, which suggests the members are filled only
    once the account is at a limit. Unknown: whether a plain `/api/oauth/usage` (the provider-API
    collector's request) carries them, which member a given account gets, and whether
    `available` / `usable_now` distinguish "usable now" from "next available at" on an account
    that is not limited ([Banked resets](#banked-resets), mapping U).
    - Option A (proposed, current): read them passively wherever they appear (the proxy sees
      Claude Code's own `at_wall` calls); the collector's request is unchanged; the NEEDS-LIVE
      step of AL27 confirms the mapping.
    - Option B: the collector adds `at_wall=1&skip_spend=1` to its request. That is a new request
      shape, gated like any new read by AL-AREQ11 and CRED-SEL OD-1, and is not taken before the
      live step shows it spends nothing and changes nothing.

    **Decided (cloud-mgr under the operator's decision, 2026-12-10): Option B.** The
    usage body is requested with `?cedar_ember=1&skip_spend=1` (`at_wall=1&skip_spend=1`
    at a limit) where it carries the grants. `live_usage_request_variants_compared`
    (2026-12-10) found that the full login's bearer request answers no `cedar_ember`
    member in any variant, while claude.ai's web session (the request its usage page
    makes) answers every grant. So the browser collector's claude.ai request carries
    `cedar_ember=1&skip_spend=1`, and the cloud launcher reads each account through its
    web session (milestone CLD-M10); the provider-API collector's plain request is
    unchanged, and setup tokens (no `user:profile`) are never sent it.

15. **Open (AL27): Codex's `rate_limit_upsell`.** The parser notes its presence; nothing stores it.
    Storing it would need a column (it is no window value), and Codex shows it only for the
    signed-in account. Proposed: leave it unstored until a surface needs it.
    **Decided for now (operator, 2026-11-04): unstored, the current
    behaviour.** AL27's live step still confirms what Codex sends.

Items 16 to 22 came with the operator decision of 2026-10-30
([Hub as the source of truth](#hub-as-the-source-of-truth)). The decision
itself (push to the hub, display from the hub, a marked local fallback) is
taken; these are the parts it left open.

16. **Decision Needed: the hosted service as a hub.** The real-hosted branch
    serves no account-limit table and its executor gateway stores no
    executor report
    ([issue](../issues/2026-10-26-a-hosted-executor-gateway-stores-no-executor-account-limit-reports.org)),
    so an operator whose fleet is enrolled with the hosted service has no
    hub for account limits and every surface shows `local_only` or the
    fallback.
    - Option A (proposed): the hub is a self-hosted `ah server start` for
      now; a catalog entry of the hosted service is `unsupported`, said in
      plain words on every surface.
    - Option B: the hosted service serves the tables per organization,
      under its posture rules for operator-private metadata (account names
      and aliases are often email addresses). That is a platform decision
      (`platform/specs`), not this spec's.

    **Decided (operator, 2026-11-04): Option A, as built.** A catalog entry of
    the hosted service answers the reads `404` or `503`, read as
    `unsupported` and worded "<hub> does not serve account limits".

17. **Decision Needed: the fallback's staleness bound.** Proposed:
    `fallback-max-age` 24 h, beyond which the fallback shows only this
    device's own rows. The operator may prefer a shorter bound (other
    devices' 5-hour windows are meaningless after 5 h), a per-window-kind
    bound (5 h for `rolling_5h`, 7 d for `weekly`), or keeping every row and
    relying on each row's own `stale` mark.
    **Decided (operator, 2026-11-04): 24 h, as built**
    (`DEFAULT_FALLBACK_MAX_AGE`).
18. **Decision Needed: a refresh asked from a surface that reads the hub.**
    The scheduler runs on devices, so the hub answers a refresh `503`, and
    the WebUI served by the hub, a CLI on a machine with no daemon, and any
    surface whose device does not hold the account's credential cannot
    refresh it.
    - Option A (proposed): a refresh stays an action of the device the
      surface runs on; the hub's own WebUI hides the button and says which
      devices last refreshed the account.
    - Option B: the hub forwards a refresh to a device that holds the
      account (the one whose `device_status` last served it), over the
      device's existing connection. That needs a hub-to-daemon request
      channel the daemon does not have, and it overlaps Open Question 4's
      Option B (a per-account collection lease).

    **Decided (operator, 2026-11-04): a refresh stays the device's action, as
    built.** This differs from Option A in one point: the hub's own WebUI
    does not hide the Refresh button. A refresh asked there is answered
    `503`, and the page says "No refresh is possible here: refresh runs in
    the Agent Harbor daemon" (`refreshFailureMessage`). The detail names the
    device of each account's last refresh by its `device_id` (AL39). The hub
    forwards nothing (no Option B).

19. **Decision Needed: an account removed on one device and kept on
    another.** The hub lists the union of the devices' latest rosters, so
    an account stays listed while any device still registers it, and a
    device that is never seen again keeps its roster's accounts listed.
    - Option A (proposed): the union, with a roster older than 30 days
      ignored.
    - Option B: the hub keeps a registry of its own (`account_id`, agent,
      name), edited by `ah accounts add` and `remove` through it.

    **Decided (operator, 2026-11-04): the union, as built, with no age
    bound.** The hub lists the union of every device's latest roster
    (`AccountLimitStore::roster_union`). Unlike Option A as proposed, no
    roster is ignored for its age, so a device that is never seen again
    keeps its roster's accounts listed.

20. **Decision Needed: other devices' facts in the fallback.** The AL16
    pull brings windows only, so the fallback shows this device's
    credential facts and no other device's (§ The local fallback copy).
    - Option A (proposed): accept it; the fallback is a degraded view and
      says so.
    - Option B: extend `GET /account-limits/sync/windows` (or add a sibling
      route) to pull facts and device status into the local copy too.

    **Decided (operator, 2026-11-04): Option A, as built.**

21. **Decision Needed: the name of `sync-server`.** The key now names the
    hub that every surface reads, not only the sync target. Proposed: keep
    it, since renaming a key that chooses where the operator's account
    names go churns every configuration; the alternative is `hub` with
    `sync-server` read as an alias, as `credentials.usage-refresh.enabled`
    is for `refresh-enabled`. **Decided (operator, 2026-11-04): keep
    `sync-server`, as built**; no `hub` alias exists.
22. **Decision Needed: `ah account-limits` and `ah credentials status`.**
    AL34 built the verb as `ah credentials status` under another name, one
    implementation with byte-identical output, and left open whether
    `ah credentials status` keeps its limits table. AL42 gives the verb the
    WebUI's dense table and its underutilization order.
    - Option A (proposed): the verb prints the dense table;
      `ah credentials status` keeps its table and badges as the
      credential-centric view; both stay one reader and one `--json` shape.
    - Option B: the two stay byte-identical, and the dense table replaces
      the table of both.
    - Option C: `ah credentials status` drops its limits table and keeps
      the badges, `--refresh` and `--history`.

    **Decided (operator, 2026-11-04): Option A, as built.** The verb prints
    the dense table, and `ah credentials status` keeps its table and badges
    as the credential-centric view; both run through `run_status` with one
    `--json` shape.

23. **Open (AL44, the operator, 2026-10-30): an element of the dashboard the operator questioned.**
    The operator named one element of the dense table as one they do not think should exist ("what
    is this presumed thing? I do not think it should exist") and has not yet identified it on the
    page. The likely one is the presumed 0 % of a rolled-over window
    ([Staleness and presumed resets](#staleness-and-presumed-resets): the "0% (presumed)" label of
    `percentLabel` in `account-limits-vm.ts`, the dashed empty bar and "reset 14:05 — not observed
    since"). Nothing is removed until the operator identifies it. The options for the presumed 0:
    - Option A: keep it, since it is what lets the page answer "available now?" for an account
      nobody used since its reset, and rely on refresh (AL25's stale turn, AL44's "Refresh all" and
      the idle merge instance) to replace it with a real reading quickly.
    - Option B: show a rolled-over window as "reset at 14:05" with no share and no bar, and keep
      the presumed 0 only for the availability and the pacing order.
    - Option C: remove the presumption on every surface, so a rolled-over window reads unknown
      until it is read again. That changes the availability rule and the AL28 order. AL44's
      deliverable box "Remove or justify the element the operator questioned" stays open until
      this is answered. AL44's refresh fix already makes the presumption rarer: a rolled-over row
      that "Refresh all" re-reads stops being presumed, whether the provider answers with a new
      window or with an idle one.

    **Decided (operator, 2026-11-04): Option B.** The element is the presumed 0 % of a
    rolled-over window. Such a window shows "reset at HH:MM" with no share and no bar, on the
    WebUI, the TUI and the `ah credentials status` table. The presumed 0 stays only for the
    availability and the pacing order (the 5h underutilization score and the AL28 and AL45
    orders). Milestone AL51 implements it
    ([Staleness and presumed resets](#staleness-and-presumed-resets)), and it answers AL44's
    deliverable "Remove or justify the element the operator questioned".

24. **Open (AL45, the operator, 2026-11-02): base ordering as stated by operator vs as
    interpreted; 5h-depleted sub-order.** The operator asked: "add a sort level — within the
    weekly-DEPLETED group, order accounts by their weekly reset time, soonest-to-reset first. Keep
    the existing spec ordering otherwise (provider, weekly-depleted, 5h-depleted, weekly-remaining
    desc); this new level sits inside the weekly-depleted group. Applies to WebUI + TUI +
    `ah credentials status`." No spec, milestone or surface had that base ordering: "by
    provider" was grouped, then by account id (AL5), and the default order is the 5h
    underutilization score (AL28), its depleted tail tied by account id. AL45 implements the
    manager's reading, pending the operator's confirmation; this is not a blocker.
    - Option A (implemented): the default order stays the 5h underutilization score, and its
      depleted tail is weekly-depleted by the weekly reset (none stated last), then 5h-depleted
      by the 5-hour reset; "by provider" lists, within a provider, the weekly-depleted, then the
      5h-depleted in the same reset order, then the rest by weekly remaining share, most first
      ([Pacing and the underutilization score](#pacing-and-the-underutilization-score)).
    - Option B: the stated ordering is the default on every surface (grouped by provider, then the
      three tiers), replacing the 5h underutilization default, which stays selectable.
    - The 5h-depleted sub-order, which the request did not state: by the 5-hour reset, soonest
      first (implemented), or by account id, as before AL45.

    **Decided (operator, 2026-11-04): Option A, as built.** The default stays
    the 5h underutilization order, and the 5h-depleted accounts are ordered
    by the 5-hour reset, soonest first.

25. **Open (AL48, the operator's relay of the Anthropic announcement of 2026-10-30): how a
    verified Ultra account's usage answer represents the missing 5-hour limit.** The
    announcement says verified Ultra accounts have no 5-hour limit. It does not say what
    `GET /api/oauth/usage` and claude.ai's `GET /api/organizations/{org_uuid}/usage` return for
    them, and no fixture of such an account exists. AL48 reads a body as **absent** only in one
    case: `five_hour` missing or `null`, `limits[]` present with no entry of `kind` `session`, and
    `seven_day` read ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03),
    signal (a)). Anything else gives no verdict. To be answered by the NEEDS-LIVE capture of AL48
    (values replaced, shape only), on a verified Ultra, a still temporarily limited Ultra and a Max
    account:
    - Which of these does the verified account's body do? Omit `five_hour`, send it as `null`, or
      send it with a share or reset. Drop the `limits[]` `session` entry, or keep it with another
      `severity`, `is_active` or `percent`. Add a member no fixture shows (an entitlement, a
      verification flag or a tier).
    - Do the `anthropic-ratelimit-unified-5h-*` headers still come on a verified account's
      responses, and with which values? Decided (operator, 2026-11-04; step 3 of the derivation): a header
      reading flips an `absent` verdict back only when it says the 5-hour window is limited, so
      headers that keep coming cannot make the state oscillate. The accepted cost is that a
      returning 5-hour limit read only through headers shows from the next usage-API or page
      reading. If the capture shows the headers stop for a verified account, a header reading
      could be allowed to flip the verdict again.
    - Does the claude.ai Settings > Usage page draw any element in place of the "Current session"
      bar, and does the in-page JSON route answer for every profile (so the DOM signal is
      rarely used)?
    - Does the stored credential's `subscriptionType` or `rateLimitTier` change with the rename
      (`ultra`, a new `rateLimitTier`)?

    Until it is answered the rule stays as written. Signals that disagree, or a shape the rule
    does not know, never read as absent.

    **Status (operator, 2026-11-04).** The header rule stays as decided: a header reading flips
    `absent` back only when it says the 5-hour window is limited. The capture question stays
    open, pending the manager's live shape-only capture on a verified Ultra account, a still
    temporarily capped Ultra and a Max account (AL48 NEEDS-LIVE). The operator approved the
    capture.

26. **Open (AL53, operator 2026-11-04): the spacing of a refresh on view.**
    A view refresh skips an account whose last view refresh started less
    than `view-refresh-after` ago. That spacing bounds the cost of reloads,
    several tabs and the TUI ([Refresh on view](#refresh-on-view-al53-planned)).
    - Option A (proposed): 2 minutes, with `refresh-on-view` on by default
      and independent of `auto-refresh`.
    - Option B: 15 minutes, the stale turn's `auto-refresh-after`. That is
      cheaper, but a reload within a quarter of an hour of a failed refresh
      shows the same stale row.
    - Option C: no spacing beyond the in-flight dedupe, so every page open
      refreshes. Each reload then costs a call per stale account, within
      the per-host cap.

    **Open.** Option A is proposed: `view-refresh-after` is 2 minutes between on-view refreshes of the same
    account, and `refresh-on-view` is on by default and independent of
    `auto-refresh`.

27. **Open (AL54, operator 2026-11-04): the severity thresholds.** The
    cells are coloured by consumption
    ([Numeric usage coloured by severity](#numeric-usage-coloured-by-severity-al54-planned)).
    - Option A (proposed): green below 75 %, amber from 75 % (or a provider
      `warning`), red from 90 %, and red with `full` when limited or at
      100 %. These are the scheduler's `HIGH_USAGE_PERCENT` and
      `NEAR_LIMIT_PERCENT`.
    - Option B: green below 50 %, amber from 50 %, red from 80 %. That warns
      earlier, but half the fleet reads amber on a busy day.
    - Option C: thresholds per window kind, for example a lower amber for
      the weekly window, whose depletion lasts days.

    **Open.** Option A is proposed: green below
    75 %, amber from 75 % (or the provider's `warning`), red from 90 %, and
    red with `full` when limited.

28. **Open (AL54, operator 2026-11-04): the bars once the numbers are shown.** The operator said "bars optional/secondary".
    - Option A (proposed): bars shown by default as a thin secondary line
      under the number, with a toolbar toggle (WebUI) and the first column
      part to collapse (TUI) to hide them.
    - Option B: bars hidden by default and shown by the toggle.
    - Option C: no bars; the ideal-burn marker is said only in the pace
      word.

    **Open.** Option A is proposed. The AL54 design below is drafted to Option C (no bars, the marker said in the pace word) until this is answered. The cells show numbers only, with no bar and
    no toggle, on the WebUI, the TUI, `ah account-limits` and
    `ah credentials status`. The pace is said by the word beside the number,
    which the WebUI gains, by the ETA and in the hover text and the row
    detail; only the marker's graphic is dropped
    ([Numeric usage coloured by severity](#numeric-usage-coloured-by-severity-al54-planned),
    "Where the pace goes when the bar goes"). AL51's `reset at 14:05` and
    AL48's "No 5h cap" cells stay as they are.

29. **Open (AL55, operator 2026-11-04): hide or collapse dead accounts.**
    The operator asked to "HIDE or clearly separate" them
    ([Dead accounts](#dead-accounts-al55-planned)).
    - Option A (proposed): one collapsed group at the end of the table,
      "Dead accounts (3)", with a "Dead" state filter and a toggle; the CLI
      leaves them out with a counting footer.
    - Option B: hidden entirely by default, with only the filter showing
      them and no count in the table.

    **Open.** Option A is proposed: one collapsed
    "Dead accounts (N)" group with a count, a "Dead" filter, and a one-line
    CLI footer with the count.

30. **Open (AL55, operator 2026-11-04): when an account becomes dead.** A
    device is gone after `holder-gone-after` without a roster, and a
    signed-out or expired login is dead after `dead-after` without a
    reading.
    - Option A (proposed): 7 days for both. A live device restates its
      roster every 10 minutes, and a week keeps a lapsed login in the main
      table, with AL30's "Re-authenticate" note, long enough to act on.
    - Option B: `holder-gone-after` 30 days (Open Question 19's proposed
      bound), `dead-after` 7 days.
    - Option C: no grace for a signed-out or expired login (dead at once),
      7 days for a gone device.

    **Open.** Option A is proposed: 7 days, so an account expired or signed out for 7 days moves to the dead group, and a fresh sign-in brings it back at once. A retired account is proposed dead at once. `holder-gone-after` belonged to AL55-hub's withdrawn holder design; its
    reworked counterpart is Open Question 35.

31. **Who may forget an entry no device holds (AL55-hub). Decided 2026-11-14:
    Option B; moot if the 2026-11-21 rework of AL55-hub, which has no forget
    route, is approved.** The operator chose: only an operator credential not bound
    to a device (an `ah login` session, an unbound named key, the hub host's
    WebUI cookie) may forget or undo; device keys stay read-only for the
    listing. The audit record is `forgotten_by`, the account id, the time
    and the action. The options weighed were:
    - Option A: any credential that may read the fleet view, device-bound
      named keys included. Not chosen.
    - Option B: operator credentials only (chosen).
    - Option C: no forget route; only the hub host's CLI against its
      database. Not chosen.

32. **Withdrawn 2026-11-21 (AL55-hub, agent proposals 2026-11-14): two
    details of Open Question 31's Option B that the operator did not
    state.** Withdrawn with the forget route; kept for the record. The operator
    decided who may forget and that the audit record holds `forgotten_by`,
    the account id, the time and the action. The AL55-hub draft adds two
    values of its own, which the operator has not confirmed:
    - (a) the refusal for a credential that may not forget is `403` with
      `reason: "forget_requires_operator"`. Proposed so a client can tell
      this refusal from `409 has_live_holder` and from an unauthenticated
      `401`.
    - (b) `forgotten_by` is the operator credential's name, and the
      literal `ui` when the hub host's WebUI cookie made the request,
      because that cookie names no credential.

    Neither was decided.

33. **Open (AL55-hub, 2026-11-21): roster entries the vault does not
    list.** The test entries that prompted AL-AREQ16 are accounts that a
    device's roster names on the hub. Are they also in the operator's vault?
    - Option A (proposed): the listing takes its accounts from the vault
      and leaves out every roster entry the vault does not list, as
      VAR-AREQ1's constraint requires of a host registry. If the test
      entries are not in the vault, they disappear with no purge; if they
      are, the operator removes them with `ah credentials remove`.
    - Option B: keep listing roster-only entries, marked "not in the vault".

    **Open.** Option A is proposed. Implication: the hub needs read access
    to the vault registry; a hub that has none lists no accounts until it
    has.

34. **Open (AL55-hub, 2026-11-21): does a reusable credential keep an
    account `usable`?** VAR-AREQ3 forbids a transparent fallback to a
    reusable credential: an API key serves only a scope it uniquely
    provides.
    - Option A (proposed): any usable credential counts, reusable or
      rotatable, matching the steer's "reusable or rotated credentials".
    - Option B: only a usable rotatable member counts, so an account with
      an API key and an empty pool is `no_usable_credential` for ordinary
      work.

    **Open.** Option A is proposed. Implication: under A, an account whose
    pool is empty but which has an API key raises no alert, although
    VAR-AREQ3 keeps it unavailable for ordinary work.

35. **Open (AL55-hub, 2026-11-21): when a rotatable credential's holder
    makes it unusable.** A rotating credential's secret is on its holder
    only (Q84), so a holder that is gone takes the credential with it.
    - Option A (proposed): a rotatable credential stops counting as usable
      when its holder has not synced with the vault for 7 days.
    - Option B: the holder's absence never makes a credential unusable;
      only its own status does.

    **Open.** Option A is proposed. Implication: under B, an account whose
    only credential sits on a dead workstation shows `usable` and raises no
    alert.

36. **Open (AL55-hub, 2026-11-21): alerting a `renewable` account.**
    - Option A (proposed): no alert while the unattended mint runs. A
      failed mint moves the account to `no_usable_credential` at once,
      with the failure in the alert.
    - Option B: alert at once, at a lower priority, even while it mints.

    **Open.** Option A is proposed. Implication: under A, an account that
    renews itself never reaches the inbox.

37. **Open (AL55-hub, 2026-11-21): the alert's priority and routes.** The
    steer calls the state "highly alertable".
    - Option A (proposed): the highest inbox priority, delivered through
      `PresenceAware`, so it also reaches the operator's active device.
    - Option B: the inbox only.

    **Open.** Option A is proposed. Implication: under A, every account
    that loses its last credential notifies the operator beyond the
    inbox, once, until remedied.

## Planned Changes

All of this document is planned work. Milestones AL1-AL38 in
[2026-10-21-Account-Limits-Dashboard.milestones.org](../milestones/2026-10-21-Account-Limits-Dashboard.milestones.org)
and AL39-AL55 in
[2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org](../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org)
implement it in dependency order. A read-only dashboard lands first, and
the collectors follow:

1. **A visible dashboard (AL1-AL5).** The store and its legacy import
   (AL1), passive recording of proxy limit headers (AL2), the read-only
   REST list and SSE (AL3), the read-only CLI table (AL4) and the read-only
   WebUI page (AL5), which the Electron app also shows.
2. **More data without a scheduler (AL6-AL9).** Credential expiry facts
   from local metadata (AL6), the registry-backed `/credentials` and its
   link to the dashboard (AL7), passive recording of the agents' own
   usage-call bodies (AL8), and selection and the wait-out reading the
   store (AL9).
3. **Active collection (AL10-AL14, AL19).** The scheduler in device
   daemons (AL10), manual refresh on REST and the CLI (AL11) and the WebUI
   button (AL11b), the provider API collectors for Claude (AL12) and
   ChatGPT and Gemini (AL12b), the agent-screen collector (AL19, pulled
   ahead of AL13 on 2026-10-23), the browser collectors (AL13), and Copilot
   and OpenRouter with the coverage table (AL14).
4. **Collector health (AL24, AL22, AL23).** Variant recognition in the
   fallback and body parsers (AL24), the opt-in breakage telemetry client
   (AL22) and the fallback exercise (AL23); see
   [Collector health](#collector-health).
5. **Multi-device synchronization (AL15-AL17).** The ingest endpoint and
   the proxy buffer sink (AL15, pulled ahead for AL2c), workstation sync
   with the server (AL16), and executor and remote-proxy reporting (AL17).
6. **Liveness (AL25, AL-AUTO-REFRESH, operator priority 2026-10-25).** A
   stale reading triggers a refresh through the account's quota-free path,
   setup-token Claude accounts are read by the bounded probe (unattended
   within its bounds, on `--refresh` always), and every surface marks a
   refresh in flight; see
   [Staleness-triggered refresh](#staleness-triggered-refresh-and-the-setup-token-probe).
   AL26 (AL-FALLBACK-TELEMETRY, operator request 2026-10-26) extends its
   hook: the fallback chain of an active refresh, the refresh record, the
   WebUI's live refresh, a breakage hand-over per fallback taken, and
   breakage reports from the proxy's prepared sessions; see
   [The fallback chain of an active refresh](#the-fallback-chain-of-an-active-refresh).
7. **Deferrable (AL18, AL19b, AL20, AL21).** History retention tiers and
   `--history` (AL18), the passive agent limit messages (AL19b), the
   DeepSeek, Kimi and Z.ai collectors (AL20), and the Electron menu entry
   and notifications (AL21).
8. **The dashboard polish (AL44, AL-WEBUI-POLISH, operator request
   2026-10-30).** Provider icons, the "Resets" column, the bars without
   printed percentages, the ETA to each limit
   ([Pacing and the underutilization score](#pacing-and-the-underutilization-score)),
   friendly local times, a restyled table, and a "Refresh all" that
   refreshes every account it accepts and says per row why it skipped the
   others ([Refresh scheduler](#refresh-scheduler)); the element the
   operator questioned is answered by Open Question 23's decision
   (2026-11-04) and changed by AL51 (item 12).
9. **The depleted groups (AL45, operator request 2026-11-02).** Within
   the depleted accounts, weekly-depleted ones by their weekly reset,
   soonest first, then 5h-depleted ones by their 5-hour reset, in the
   default order and within each provider of the by-provider order, whose
   other accounts go by weekly remaining share, most first; on the WebUI,
   the TUI, `ah account-limits` and `ah credentials status`
   ([Pacing and the underutilization score](#pacing-and-the-underutilization-score)); the
   operator confirmed the reading on 2026-11-04 (Open Question 24, Option A).

10. **Accounts with no 5-hour limit (AL48, operator 2026-11-03).** The 5-hour limit may be
    absent, as on a verified Ultra account. AL48 adds the marker rows and the served
    `five_hour_limit` and `plan`, and makes the weekly window the sole binding of such an account
    in the score, the ETA and every order. The 5h cell shows "No 5h cap" on the WebUI, the TUI and
    the CLI ([Accounts with no 5-hour limit](#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).
    The facts await AL48's live step and Open Question 25.

11. **Usage JSON with only `limits[]` (AL50, operator 2026-11-04).** The Anthropic body and the
    claude.ai in-page JSON are read through `limits[]` when they carry neither `five_hour` nor
    `seven_day`; an empty `limits[]` is "no subscription windows" and an unknown `kind` is
    skipped ([Provider sources](#provider-sources)). **U** until its live capture.
12. **A rolled-over window shows its reset time only (AL51, Open Question 23 Option B,
    operator 2026-11-04).** Implemented: "reset at 14:05" with no share and no bar on the
    WebUI, the TUI, `ah account-limits` and `ah credentials status`; the availability and the
    orders unchanged ([Staleness and presumed resets](#staleness-and-presumed-resets)). The
    live check remains.
13. **Account selection reads an absent 5-hour limit (AL52, AL48-SEL, operator 2026-11-04).**
    The AL48 selection note, implemented in this campaign as rule AL48-SEL of
    [Credentials-Management.md](Credentials-Management.md#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52),
    with its decision table proposed for the operator. Implemented (2026-11-05) except rows 2
    and 3 of that table, which await the operator; the NEEDS-LIVE check remains.
14. **Refresh on view (AL53, AL-AREQ14, operator 2026-11-04).** ☐ Opening the WebUI page or
    the TUI limits page refreshes its no-data, rolled-over and stale rows through the trigger
    `view`, after the table is drawn, each row updating on its own
    ([Refresh on view](#refresh-on-view-al53-planned)); Open Question 26, open
    (2 minutes, on by default).
15. **Numeric usage coloured by severity (AL54, AL-AREQ15, operator 2026-11-04).** ☐ The 5h and
    weekly cells print the share, coloured green, amber and red by the shared thresholds, on the
    WebUI, the TUI, `ah account-limits` and `ah credentials status`, with the pace word beside it
    and no bar on any surface; superseding AL44's bars and its removal of the percentage
    ([Numeric usage coloured by severity](#numeric-usage-coloured-by-severity-al54-planned));
    Open Questions 27 and 28, open.
16. **Dead accounts (AL55, AL-AREQ16, operator 2026-11-04; device side, 2026-11-05).** ☐ Retired
    accounts and logins expired or signed out for 7 days, classified by each surface, in a
    collapsed "Dead accounts (N)" group with a "Dead" filter, and on the CLI a footer, `--dead`
    and `--all`; entries no device holds stay listed
    ([Dead accounts](#dead-accounts-al55-planned)); Open Questions 29 and 30, open.
17. **Accounts without a usable credential (AL55-hub, Proposed).** ☐ Each vault account's
    credential health on the hub's reads, a level-triggered inbox alert while an account has
    no usable credential, and the hub's listing taken from the vault. Owner hub-auth
    (assigned 2026-11-08); reworked 2026-11-21 to the operator's steer; spec Proposed, not
    approved; Open Questions 33 to 37 open, and the conflict with AL-AREQ16 awaits the
    operator; code waiting on spec approval
    ([AL55-hub](#al55-hub-accounts-without-a-usable-credential)).

The 2026-10-23 re-prioritization set the queue after the Claude
manual-refresh path as AL11b, AL12b, AL19, AL13, AL14, AL24, AL22, AL23,
AL16, AL17, AL18, AL19b, AL20, AL21. None of these delays the first visible
limits, which AL1-AL12 already provide.

As each milestone lands, the corresponding section here moves to
present-tense description, and the Implementation Status table is updated.
When the milestones complete, the following follow-ups apply:

- [Credentials-Management.md](Credentials-Management.md) § "Known Gaps" and
  § "`ah credentials refresh-usage`" are rewritten to point here.
- The ✓ for the local REST API in
  [Credential-Automation.md](Credential-Automation.md) § Implementation
  Status is corrected to ⚠ (AL7: the daemon lists the real registry
  read-only; the REST actions over the real vault remain deferred).
- The stale `x-codex-*-reset-after-seconds` wording in that spec and in the
  `limit_reset.rs` module documentation is updated to `-reset-at`, which
  Codex sends today.

Bankable resets (milestone AL27):

- ⚠ **Read and display (AL27).** Implemented (2026-10-26); the live step is pending. Follow-ups:
  the agent-screen collector's Codex TUI route must stop sending the reserve opt-in (open issue,
  `collection_mode.rs`); the Claude mapping is confirmed or corrected after the live step (Open
  Question 14); the per-credit list (OD-33) and the claim are account selection's.

The dashboard's order and density (milestone AL28):

- ⚠ **Dense table and the 5h underutilization sort (AL28, AL-WEBUI-SORT with AL-WEBUI-DENSE).**
  Implemented (2026-10-27); the visual check on the operator's dashboard is pending. Follow-up for
  account selection (CRED-SEL / MAS, the credential-acquisition campaign): read the 5-hour pacing
  from `ah_account_limits::pacing` rather than defining a second metric
  ([Pacing and the underutilization score](#pacing-and-the-underutilization-score)). `ah
credentials status` keeps its own `--sort` (availability, provider); ordering it by the score
  is not part of AL28.

Plans read by the subscription model (milestone AL31):

- ⚠ **`subscription` on accounts and credential updates (AL31).** Implemented (2026-10-31); see
  [Plans and subscriptions](#plans-and-subscriptions). Rust (`plan_view`, `subscription_view`)
  and WebUI (`toSubscriptionModel`, the row label) tests pass. Pending: the shared-subscription
  surfaces, which wait for Subscription-Model SM2 and its recorded fixtures from the operator
  workstation.

User-facing guidance (milestone AL30):

- ⚠ **Re-authenticate, update and no-source notes (AL30).** Implemented (2026-10-31); see
  [Upgrade and re-authentication guidance](#upgrade-and-re-authentication-guidance). View model
  and component tests pass (drift renders the update note, a refused credential the re-auth note
  with its command, a known-good account none, dismissal hides it). The visual check on the
  operator's dashboard is pending.

MiniMax as a limit provider (milestone AL29; [Account-Onboarding.md](Account-Onboarding.md) OB2):

- ⚠ **`minimax` provider and the `minimax.remains` collector (AL29).** Implemented (2026-10-29); the
  live step is pending. `LimitProvider::Minimax` and `CredentialFamily::Minimax` (stored `minimax`),
  read from an OpenCode account's `minimax` key like AL20's providers; a migration widens the
  `limit_provider` CHECK of `account_limit_windows` and `account_limit_observations` on both
  backends (SQLite rebuilds the two tables, every row copied); the surface is appended to the
  breakage registry with `v1`. The collector reports each metered model's window, total and reset,
  and leaves the used share and status **unknown**: the community sources disagree on whether
  `current_interval_usage_count` counts used or remaining requests, and AL-AREQ9 forbids a guessed
  reading. NEEDS-LIVE (operator workstation): one `ah credentials status --refresh --provider
minimax` against the console's usage bar settles the member's meaning (then the share is
  computed), the origin (`www.minimax.io` or `api.minimax.io`), whether the endpoint needs the
  `GroupId`, and whether a refused key answers 401 or HTTP 200 with a non-zero
  `base_resp.status_code` (drift today). The WebUI label is `MiniMax`.

Opt-in breakage telemetry (milestone AL22):

- ⚠ **Opt-in breakage telemetry (AL22).** Implemented (2026-10-24); the
  live step is pending. Report collector drift (and the
  persistent HTTP failures listed there) through the
  [Breakage Ingestion API](Breakage-Ingestion-API.md), so maintainers see a
  provider change fleet-wide instead of waiting for an operator to file it
  by hand. The contract, the validator and the client outbox belong to that
  spec (milestones BI1, BI1b, BI5 and BI5b); this campaign implements the
  wiring against its § Account limits handoff, extended here to the header
  parser and the agent screens ([Breakage telemetry](#breakage-telemetry)):
  `DriftDetail` on `Drift`, a typed status class on the HTTP failures, the
  scheduler, the proxy recorder and the browser collector submitting to
  the daemon outbox, and never forwarding the browser runtime's
  value-bearing `details` ([Breakage telemetry](#breakage-telemetry), "How
  it is wired"). On installations that have not opted in, parser drift is
  still recorded by hand as an issue with the response shape (values
  replaced).

The hub as the source of truth (milestones AL39-AL43; operator decision of 2026-10-30, see
[Hub as the source of truth](#hub-as-the-source-of-truth)):

- ⚠ **Hub view completeness (AL39).** Implemented (2026-10-31); the `just` recipe leg and the
  live steps are pending. Devices push credential facts, their registry roster and their device
  status with their windows, executors push facts, a local write wakes the push, and the hub lists
  the roster union with every device's state.
- ⚠ **Hub-view reader, relay and fallback (AL40).** Implemented (2026-10-31); the `just` recipe
  legs and the live steps are pending. One reader for every surface, the daemon's read-through
  relay, the `view` object and the marked local fallback with its staleness bound.
- ⚠ **WebUI and Electron on the hub view (AL41).** Implemented (2026-10-31; the
  `start-servers.sh` leg passed 2026-11-01); the live steps are pending. The view line and
  fallback banner, every device's refresh state, and notifications from the fleet stream.
- ⚠ **`ah account-limits` (AL42).** Implemented (2026-10-31); the `just` recipe leg and the live
  steps are pending. The dashboard on the command line, from the hub, and `ah credentials status`
  on the same reader.
- ⚠ **The TUI limits page (AL43).** Implemented (2026-11-01); the `just` recipe leg and the live
  step are pending. The dense table in `ah tui dashboard`, live from the hub.

AL41, AL42 and AL43 depend on AL40, which depends on AL39, and can run in parallel.

- ☐ **A late answer never hides a limit (AL57).** Planned (2026-12-24;
  `issues/2026-12-24-a-late-answer-to-a-request-sent-before-a-limit-replaces-the-hubs-limited-row.org`).
  The proxy records each header reading's `request_elapsed_ms`; the store,
  the batch, the pull and the history carry it; the merge key orders a
  reading that is not live limited by its evidence time
  ([Multi-device synchronization](#multi-device-synchronization), "Merge
  rule"); and [Availability](#availability) counts a rolled-over window as
  no evidence of freshness. Chosen over the alternatives below.
  - _The proxy drops such a reading_ (it knows its own limit marks): fixes
    only the proxy that saw the limit, so a second proxy or a device
    serving the same account still overwrites it; it throws the reading
    away rather than ordering it; and it ties recording to selection state.
  - _A limited row stands until its reset_, whatever comes later: hides an
    early or banked reset, and a limit without a reset time would stand
    for ever.
