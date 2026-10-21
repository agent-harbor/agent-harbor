<!-- cspell:ignore wham cloudcode retrieveUserQuota loadCodeAssist remainingFraction resetTime modelId tokenType copilot_internal openrouter deepseek moonshot zai ULID upsert upserts skew jitter YYYYMMDDNNNNNN chatwidget Workos Awork -->

# Account Limits Dashboard

> **Status:** ☐ Planned. Milestones AL1-AL15 in
> [2026-10-21-Account-Limits-Dashboard.milestones.org](../milestones/2026-10-21-Account-Limits-Dashboard.milestones.org).
> Goals are `[status:proposed]` until the developer confirms them. The
> current state of the code is described in [Current state](#current-state),
> verified against `agents` @ `c7326da697` on 2026-10-21.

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
- **synchronization** of observations from every device of the operator to
  their self-hosted Agent Harbor server;
- four **surfaces** over the same data: REST, the CLI, the WebUI and the
  Electron app.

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

## Implementation Status

| Component                                     | Status | Notes                                                                                                                                                                                      |
| --------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Limit-window store (daemon DB)                | ☐      | AL1. Today: one `RateLimitInfo` per account in `accounts.toml`                                                                                                                             |
| Passive recording of proxy headers and bodies | ☐      | AL2. Today: limit headers are parsed only on 429s, to classify the fault                                                                                                                   |
| Selection and wait-out read the store         | ☐      | AL3                                                                                                                                                                                        |
| Credential expiry facts                       | ☐      | AL4. Today: one `telemetry.expires_at` per account                                                                                                                                         |
| Refresh scheduler in the daemon               | ☐      | AL5. Today: `ah credentials refresh-usage` loops in the foreground                                                                                                                         |
| Provider API collectors                       | ☐      | AL6, AL7                                                                                                                                                                                   |
| Browser collectors                            | ⚠     | Claude (DOM) and Gemini exist but are unverified and partly wrong ([issue](../issues/2026-10-21-gemini-usage-collector-calls-a-quota-api-shape-that-does-not-exist.org)); AL8 reworks them |
| Agent-output collector                        | ☐      | AL9                                                                                                                                                                                        |
| REST API, registry-backed `/credentials`      | ☐      | AL10                                                                                                                                                                                       |
| CLI `ah credentials status`                   | ☐      | AL11                                                                                                                                                                                       |
| WebUI dashboard                               | ☐      | AL12                                                                                                                                                                                       |
| Electron app                                  | ☐      | AL13                                                                                                                                                                                       |
| Server sync (workstation daemons)             | ☐      | AL14                                                                                                                                                                                       |
| Executor and remote-proxy reporting           | ☐      | AL15                                                                                                                                                                                       |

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

### AL-AREQ4: Queryable through REST, the CLI, the WebUI and the Electron app

The same data is available through the REST API, the `ah` CLI, the WebUI
and the Electron app. Rationale: agents and scripts consume REST and the
CLI; the operator reads the WebUI and the desktop app. Observed: the four
surfaces show the same values for the same account at the same moment.

### AL-AREQ5: Observations from every device reach one place

Usage observed on any of the operator's devices (the workstation daemon, the
fleet executors, the remote LLM proxy) is merged on the operator's
self-hosted Agent Harbor server. Every device shows the merged state when it
can reach the server, and its own last known state when it cannot.
Rationale: an account used on executor A changes what the workstation should
choose. Observed: a usage spike recorded on an executor appears on the
workstation's dashboard.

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
    weekly windows are merged
    ([issue](../issues/2026-10-21-usage-observations-merge-the-5-hour-and-weekly-windows-into-one-record.org)).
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
  - **Gemini.** Gemini is fetched from an endpoint shape that the provider
    does not serve
    ([issue](../issues/2026-10-21-gemini-usage-collector-calls-a-quota-api-shape-that-does-not-exist.org)).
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
  - RAR wait-out and parking (`rate_limit_wait.rs` in `llm-api-proxy`,
    `rate_limit_parking.rs` in `ah-local-db`, `RateLimitWakeWorker` in
    `crates/ah-rest-server/src/rate_limit_wake.rs`) take the reset time from
    the fault.
- **Surfaces.**
  - `GET /api/v1/credentials` (`crates/ah-rest-server/src/credentials_provider.rs`,
    `CredentialHealthView`) carries no usage fields. Production builds it on
    an always-empty `InMemoryCredentialsProvider`
    (`DefaultServerDependencies::build` in `dependencies.rs`;
    [issue](../issues/2026-10-21-the-production-credentials-rest-api-serves-an-always-empty-in-memory-provider.org)).
  - The WebUI Credentials page (`webui/app/src/routes/portal/credentials.tsx`,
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
  `account_id = "<agent>:<name>"`. `<agent>` is the `AgentSoftware`
  serialization and `<name>` is the registry name. This pair is already the
  registry's uniqueness key ([Credentials-Management.md § Account
  Metadata](Credentials-Management.md#account-metadata)), and it is
  preserved by vault sync across devices.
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

The store is `AccountLimitStore<'a> { pool: &'a AnyPool }` in
`crates/ah-local-db/src/account_limits.rs`, written in the pattern of
`LlmProxyStore` (`llm_proxy.rs`) with `portable(...)` SQL. The pure model
(types, parsers, the merge rule, staleness and availability) lives in
`crates/ah-credentials/src/account_limits/`, so the proxy, the CLI and the
server share one implementation.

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
- a provider limit id: Codex `additional_rate_limits[].limit_name`, or
  `x-<limit_id>-` headers other than `codex`;
- a bucket: `<modelId>/<tokenType>` for Gemini.

`label` is the provider's human-readable name of the window, where it has
one.

#### `account_limit_windows`: latest state per window

One row per `(org_id, account_id, window_kind, scope)`. This is what the
dashboard reads.

| Column           | Type         | Notes                                                                                                     |
| ---------------- | ------------ | --------------------------------------------------------------------------------------------------------- |
| `org_id`         | TEXT         |                                                                                                           |
| `account_id`     | TEXT         | `<agent>:<name>`                                                                                          |
| `agent`          | TEXT         | `AgentSoftware` serialization                                                                             |
| `limit_provider` | TEXT         | See Terminology                                                                                           |
| `window_kind`    | TEXT         | CHECK against the table above                                                                             |
| `scope`          | TEXT         | `''` for account-wide                                                                                     |
| `label`          | TEXT NULL    | Provider's name for the window                                                                            |
| `used_percent`   | REAL NULL    | 0-100, _used_. A provider that reports remaining is converted (`(1 - remainingFraction) * 100`)           |
| `used`           | REAL NULL    | In `unit`, when the provider gives counts                                                                 |
| `limit_value`    | REAL NULL    | In `unit`                                                                                                 |
| `unit`           | TEXT NULL    | `messages`, `requests`, `tokens`, `credits`, `usd`, `cny`, …                                              |
| `status`         | TEXT         | `ok`, `warning` (provider-signalled or ≥ 80 %), `limited` (provider says rejected, or ≥ 100 %), `unknown` |
| `reset_at_ms`    | INTEGER NULL | Absolute reset time                                                                                       |
| `window_seconds` | INTEGER NULL | Window length when known                                                                                  |
| `observed_at_ms` | INTEGER      | Skew-corrected observation time (see [Multi-device synchronization](#multi-device-synchronization))       |
| `source`         | TEXT         | `proxy_header`, `proxy_body`, `provider_api`, `browser_page`, `agent_output`, `legacy_accounts_toml`      |
| `source_detail`  | TEXT NULL    | Header family, endpoint path or page, with no query string and no identifiers                             |
| `device_id`      | TEXT         | Device that observed it (see [Multi-device synchronization](#multi-device-synchronization))               |
| `observation_id` | TEXT         | ULID of the observation that set this row                                                                 |
| `updated_at_ms`  | INTEGER      |                                                                                                           |

#### `account_limit_observations`: bounded history

The same columns as `account_limit_windows`, plus the fields below. Rows are
append-only.

- `observed_at_raw_ms`: the device clock reading;
- `reset_basis`: `absolute` or `relative`. `relative` means the source gave
  "resets in N seconds", and the device converted that to an absolute time
  with its own clock;
- `local_seq INTEGER`: strictly increasing per device. Used for
  synchronization;
- `received_at_ms`: when this database stored it.

**Retention.** History keeps, per window:

- every observation from the last 48 hours;
- one observation per hour (the last in that hour) for 30 days;
- one per day for 180 days.

Pruning runs on the scheduler tick. This bound is enough for a usage graph
across a month and a weekly window's trend, and it keeps the table small:
with the busiest source (proxy headers on every response) deduplicated as
described below, it stays at tens of thousands of rows.

**Deduplication.** An observation whose values equal the latest row for its
window (the same `used_percent`, `used`, `status` and `reset_at_ms` ± 60 s)
updates `observed_at_ms` of the latest row but is **not** appended to
history, unless the latest stored history row for that window is older than
10 minutes. Without this rule, the proxy would write one history row per LLM
response.

#### `account_credential_facts`: expiry and health, latest per account

One row per `(org_id, account_id, device_id)`. Expiry can differ per device,
because lineages are per executor
([Credential-Automation.md § Per-Executor Lineage](Credential-Automation.md#per-executor-lineage-and-the-profile-model)).
No column holds secret material.

| Column                                                    | Notes                                                                                                                                                               |
| --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `signed_in`                                               | `signed_in`, `signed_out`, `invalid` (401/403 or revoked), `unknown`                                                                                                |
| `credential_kind`                                         | `CredentialKind` (`StaticKey`, `LongLivedIssuedToken`, `RotatingToken`, `BrowserSession`)                                                                           |
| `access_expires_at_ms`                                    | OAuth access-token expiry from the stored credential (`claudeAiOauth.expiresAt`, Gemini `expiry_date`, the JWT `exp` of Codex tokens)                               |
| `refresh_expires_at_ms`                                   | Refresh-token expiry when the provider states one; otherwise NULL, which is shown as "not stated"                                                                   |
| `issued_token_expires_at_ms`                              | Long-lived issued token (`claude setup-token`) expiry                                                                                                               |
| `session_expires_at_ms`                                   | Earliest relevant cookie expiry of the browser session (`BrowserSessionView.expiry_hint`)                                                                           |
| `plan_tier`                                               | Provider plan (`max`, `pro`, `plus`, `team`, Copilot `copilot_plan`, Gemini `currentTier.id`)                                                                       |
| `last_verified_at_ms`, `last_verify_result`               | From `HealthTelemetry`                                                                                                                                              |
| `refresh_urgency`                                         | From `compute_refresh_urgency`                                                                                                                                      |
| `factors_json`                                            | JSON array of `{kind, label, enrolled_at, health}`, copied from `FactorMetadata`. `health` is `ok`, `unverified` or `failed_last_use`. Never a seed, code or secret |
| `observed_at_ms`, `source`, `device_id`, `observation_id` | As for windows                                                                                                                                                      |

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

#### `account_limit_sync_cursors`: synchronization progress

On a device: one row per `(server_id)`, holding `last_acked_local_seq` and
`last_pulled_cursor`. On the server: one row per `(org_id, device_id)`,
holding `last_ingested_local_seq` and `clock_skew_ms`.

#### Staleness and presumed resets

Each window row is classified when it is read, and the classification is
never stored:

- **fresh**: `now - observed_at <= freshness(source)`. The freshness budget
  is 15 minutes for `proxy_header`, `proxy_body` and `agent_output`, and
  twice the scheduled interval for `provider_api` and `browser_page`, with a
  minimum of 10 minutes.
- **stale**: older than that budget.
- **rolled over**: `reset_at <= now` and `observed_at < reset_at`. The
  provider has reset the window since it was last read. Surfaces show
  "reset at <time>; not observed since". They show `used_percent` as
  _presumed_ 0, and `status` is `unknown` until a new observation arrives.
  This is what lets the dashboard answer "available now?" correctly for an
  account nobody has used since its reset.

#### Availability

`available_at(account)` is computed when a surface reads it:

- `unknown` when the account has no fresh or rolled-over window, or when
  `signed_in` is not `signed_in`. In that case the reason is given:
  `signed_out`, `invalid`, `no_source` or `stale`.
- `now` when no window is `limited`.
- Otherwise, the latest `reset_at` among the `limited` windows (the same rule
  as the wait-out:
  [Credentials-Management.md § Extracting the Limit Reset Timestamp](Credentials-Management.md#extracting-the-limit-reset-timestamp-across-session-and-weekly-windows)).

"Sort by soonest availability" orders accounts in three groups:

1. accounts available now, by the highest `used_percent` among their
   windows, lowest first;
2. accounts with a known `available_at`, earliest first;
3. accounts whose availability is `unknown`, last.

#### What happens to the `accounts.toml` snapshot

Serves: AL-AREQ1; compatibility with
[Credentials-Management.md](Credentials-Management.md).

- **One-time import (AL1).** On the first daemon start after the migration,
  each account's `telemetry.rate_limits` is imported as one observation with
  `source = legacy_accounts_toml`. Its `window_kind` comes from
  `window_seconds`: 18 000 maps to `rolling_5h`, 604 800 to `weekly`, and
  anything else (including none) to `other`. `plan_tier` goes to
  `account_credential_facts`. The import is idempotent. It is keyed by
  `(account_id, observed_at)`, so a re-run inserts nothing.
- **Writers move (AL3).** `ah credentials refresh-usage` and every collector
  write only to the store. `record_usage_observation` remains for the
  `UsageRecord` conversion, but it targets the store, and it no longer
  writes `telemetry.rate_limits`.
- **Readers move (AL3).** `score_account`, the M11 planner and the proxy's
  `cached_rate_limits` read from a `LimitSnapshotSource` trait backed by the
  store:
  - `weekly_pressure` and `new_window_bonus` read the account-wide `weekly`
    window;
  - `five_hour_risk` reads `rolling_5h`;
  - the cached reset fallback reads the window the fault names, or the
    latest `limited` window.

  `RateLimitInfo` stays as the trait's per-window value type, so the
  scoring code changes only where it chooses which window to read.

- **The field remains readable.** `HealthTelemetry::rate_limits` keeps its
  serde default, so older files still parse. After the import, `save_registry`
  writes it as absent. Fields that are not usage (`last_verified`,
  `expires_at`, `consecutive_failures`, `next_verify_after`) stay in
  `accounts.toml`, because selection's hard exclusions read them
  synchronously. Their values are _copied_ into
  `account_credential_facts` so that they synchronize.

### Collectors

Serves: AL-AREQ1, AL-AREQ3, AL-AREQ7.

Collectors are ranked by cost. A more expensive collector runs only when no
cheaper one has produced a fresh observation for that account.

| Rank | Collector         | Cost                                                | Runs                                                    |
| ---- | ----------------- | --------------------------------------------------- | ------------------------------------------------------- |
| 1    | **Proxy headers** | Free: already in the response                       | On every response through `llm-api-proxy`               |
| 1    | **Proxy bodies**  | Free: the agent made the call                       | When an agent's own usage call passes through the proxy |
| 2    | **Provider API**  | One small authenticated HTTPS call; no inference    | By the scheduler                                        |
| 3    | **Agent output**  | Free, but low fidelity                              | When an agent prints a limit message                    |
| 4    | **Browser page**  | A headless browser session on the account's profile | By the scheduler, paced, as a fallback                  |

All collectors implement one trait in `ah-credentials`:

```rust
#[async_trait]
pub trait AccountLimitCollector: Send + Sync {
    fn id(&self) -> CollectorId; // e.g. "anthropic.oauth_usage"
    fn rank(&self) -> CollectorRank;
    fn supports(&self, account: &AccountRef) -> bool;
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

**Headers.** On **every** response, successful or not, the proxy runs
`account_limits::parse_limit_headers(provider, headers)`. It calls this
after `capture_response_headers` (`proxy.rs`) in base-URL mode, and in the
MITM paths of `mitm.rs` (`handle_http11_request` and `handle_h2_request`,
where `response.headers()` is read). The parser handles these header
families:

- **Anthropic unified (subscription):**
  - `anthropic-ratelimit-unified-5h-utilization` and `-5h-reset` map to
    `rolling_5h`.
  - `-7d-utilization` and `-7d-reset` map to `weekly`.
  - `-<w>-status` (`allowed`, `allowed_warning`, `rejected`) maps to
    `status`.
  - `-overage-utilization`, `-overage-reset` and `-overage-status` map to
    `overage`.

  The scale of `-utilization` (a fraction from 0 to 1, or a percentage) is
  **unconfirmed**. AL2 fixes it from a recorded response before the parser
  ships. The parser rejects a value it cannot place, rather than guess.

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
  `third-party/codex/codex-rs/tui/src/chatwidget/rate_limits.rs`).
- Gemini CLI calls `POST …/v1internal:retrieveUserQuota` when its cached
  quota is older than 30 s (`refreshUserQuotaIfStale` in
  `third-party/gemini-cli/packages/core/src/config/config.ts`).

These calls already pass through the MITM proxy when capture is on. When
the request path matches one of the usage paths in the provider table
below, the proxy parses the response body with that provider's parser and
records `source = proxy_body`. This is the cheapest high-fidelity source:
the agent has already paid for the call. A body is parsed in memory, and
only the derived window fields are kept.

**Sink.** The proxy writes observations through an `AccountLimitSink`
trait, with three implementations:

- **(a) Direct write to the daemon database.** Used when the session
  binding names the database. This is the same path `SessionAccountLedger`
  uses (`Database::open_sqlite_path` in `rate_limit_wait.rs`).
- **(b) A bounded in-memory buffer.** Used when no database is known. The
  proxy flushes it to the daemon's
  `POST /api/v1/account-limits/observations:batch` on its loopback session
  listener, authenticated with the session token.
- **(c) The server ingest endpoint (AL15).** Used by the remote proxy
  (`serve-remote`). It authenticates with its proxy service token, extended
  with an `account-limits:write` scope.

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
is sent.

#### Rank 3: agent output

Agents print limit messages that include a reset time, for example:

- Claude Code: a line of the form `<limit> · resets <time>`. The 2.1.300
  binary carries the templates `${…} · resets ${…}` and
  `${…} · limit resets ${…}`; the exact wording per limit is
  **unconfirmed**, and AL9 takes it from recorded output;
- Codex: "You've hit your usage limit. … Try again at 3:05 PM.", or
  "Try again at Mar 4th, 2026 3:05 PM." when the reset falls on another
  day, in local time (**C**, `retry_suffix` and `format_retry_timestamp` in
  `third-party/codex/codex-rs/protocol/src/error.rs`).

A parser in `ah-credentials::account_limits::text` turns a matched line into
an observation with `status = limited` and a reset time, and nothing more.
It is hooked where the daemon ingests session output events
(`crates/ah-rest-server/src/ahr_events.rs`); AL9 names the exact
subscriber. The patterns are per agent version and tested against recorded
output fixtures with invented values. A pattern that does not match records
nothing. It never records a guessed value.

#### Rank 4: browser pages

This is the fallback for accounts whose only usable credential is a browser
session, and for providers with no usable API. It runs
`ah browser run-script --profile <browser_profile> --service <svc> --json`
through the existing Electron automation host (`execute_browser_script`,
`crates/ah-cli/src/browser.rs`), with an extended `browser_usage_runtime.js`.
The rules:

- **Prefer data over DOM.** Inside the page, the collector first fetches the
  JSON the web app itself loads, sent from the page with the page's own
  cookies. Examples: the usage JSON behind claude.ai Settings > Usage, and
  `/backend-api/wham/usage` on chatgpt.com. DOM scraping is the last
  resort, and those endpoints are **unconfirmed** (see the provider table).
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

### Provider sources

Status marks the evidence: **C** means confirmed in the provider's own
client source or official documentation; **U** means unconfirmed (community
tools, inference, or names without a confirmed layout). Paths under
`third-party/` are the source clones in this workspace. Line numbers are
approximate anchors as of 2026-10-21; the symbol names are the durable
identifiers.

| Limit provider (agents)                                                       | Rank 1: headers                                                                                                                                                                                                   | Rank 1/2: usage endpoint                                                                                                                                                                                                                                                                                                                                                                                                                                  | Rank 4: browser                                                                              | Windows produced                                                                                                                              |
| ----------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| `anthropic` (Claude subscription)                                             | `anthropic-ratelimit-unified-*` (**C** names, from the Claude Code 2.1.300 binary strings and `limit_reset.rs`; **U** utilization scale)                                                                          | `GET https://api.anthropic.com/api/oauth/usage` with `anthropic-beta: oauth-2025-04-20` and the OAuth bearer (**C** path, header and keys `five_hour`, `seven_day`, `seven_day_opus`, `seven_day_sonnet`, `extra_usage`, from the binary strings; **U** layout `{utilization, resets_at}`). **U**: whether a `setup-token` (inference-scoped) may call it                                                                                                 | claude.ai Settings > Usage: the page's own JSON (**U** path), then the DOM                   | `rolling_5h`, `weekly`, `weekly/opus`, `weekly/sonnet`, other `seven_day_*` scopes, `credits` (extra usage)                                   |
| `anthropic-api` (API key)                                                     | `anthropic-ratelimit-{requests,tokens,…}-*` (**C**, Anthropic docs; `health.rs` already parses them)                                                                                                              | none                                                                                                                                                                                                                                                                                                                                                                                                                                                      | none                                                                                         | `per_minute/*`                                                                                                                                |
| `openai-chatgpt` (Codex, ChatGPT)                                             | `x-codex-*` (**C**, `codex-api/src/rate_limits.rs` `parse_rate_limit_for_limit`, about lines 57-96); the in-stream `codex.rate_limits` event (**C**, `responses_websocket.rs`, `protocol.rs` `RateLimitSnapshot`) | `GET https://chatgpt.com/backend-api/wham/usage` with the bearer and `ChatGPT-Account-Id` (**C**, `backend-client/src/client/rate_limit_resets.rs` about lines 124-129; payload `codex-backend-openapi-models/src/models/rate_limit_status_payload.rs`, `rate_limit_window_snapshot.rs`): `plan_type`, `rate_limit.{primary,secondary}_window.{used_percent, limit_window_seconds, reset_after_seconds, reset_at}`, `credits`, `additional_rate_limits[]` | chatgpt.com: the same endpoint fetched from the page with the session's access token (**U**) | `rolling_5h`, `weekly`, per-limit scopes, `credits`                                                                                           |
| `google-code-assist` (Gemini CLI OAuth)                                       | none known                                                                                                                                                                                                        | `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota`, body `{project}`, Google OAuth (**C**, `gemini-cli/packages/core/src/code_assist/server.ts` `retrieveUserQuota`; `types.ts` `buckets[]{remainingAmount, remainingFraction, resetTime, tokenType, modelId}`); tier from `loadCodeAssist` `currentTier`/`paidTier` (**C**)                                                                                                         | gemini.google.com: none known (**U**)                                                        | `other/<modelId>/<tokenType>` until the bucket period is confirmed                                                                            |
| `google-code-assist` (Antigravity)                                            | none known                                                                                                                                                                                                        | `v1internal:retrieveUserQuotaSummary` (**U**: appears only in the proxy's route allowlist, `mitm.rs` `is_known_llm_backend_support_endpoint`)                                                                                                                                                                                                                                                                                                             | none                                                                                         | `other/*`                                                                                                                                     |
| `google-api` (Gemini API key)                                                 | none known (**U**)                                                                                                                                                                                                | none                                                                                                                                                                                                                                                                                                                                                                                                                                                      | none                                                                                         | none: the dashboard shows "no limit source"                                                                                                   |
| `github-copilot` (Copilot CLI)                                                | none known                                                                                                                                                                                                        | `GET https://api.github.com/copilot_internal/user`, GitHub OAuth (**U**: community `copilot-api`; only a mock in `scripts/probe_agent_credential_reload.py`): `copilot_plan`, `quota_reset_date`, `quota_snapshots.{chat,completions,premium_interactions}.{entitlement, remaining, percent_remaining, unlimited}`. Monthly reset on the 1st at 00:00 UTC (**C**, GitHub docs)                                                                            | github.com/settings/copilot (**U**)                                                          | `monthly/premium_interactions`, `monthly/chat`, `monthly/completions`                                                                         |
| `cursor` (Cursor, Cursor CLI)                                                 | none known                                                                                                                                                                                                        | `cursor.com/api/usage?user=…` with the `WorkosCursorSessionToken` cookie (**U**, community notes)                                                                                                                                                                                                                                                                                                                                                         | cursor.com dashboard: the page's own JSON, then the DOM (**U**)                              | `monthly` (billing cycle), per-model scopes when given                                                                                        |
| `xai` (Grok)                                                                  | none documented; 429 / `RESOURCE_EXHAUSTED` only (**C** absence, xAI docs)                                                                                                                                        | none                                                                                                                                                                                                                                                                                                                                                                                                                                                      | grok.com: none known (**U**)                                                                 | none: the dashboard shows "no limit source" and the signed-in state; agent output and 429 faults can still record `limited` with a reset time |
| `openrouter` (OpenCode, Goose with an OpenRouter key)                         | none                                                                                                                                                                                                              | `GET https://openrouter.ai/api/v1/key` (**C**, OpenRouter docs; aider reads `is_free_tier` in `third-party/aider/aider/onboarding.py`): `limit`, `limit_remaining`, `limit_reset`, `usage_daily/weekly/monthly`, `free_model_daily_requests`                                                                                                                                                                                                              | none                                                                                         | `credits`, `daily`/`weekly`/`monthly` usage, `daily/free_requests`                                                                            |
| `deepseek`                                                                    | none                                                                                                                                                                                                              | `GET https://api.deepseek.com/user/balance` (**C**, DeepSeek docs)                                                                                                                                                                                                                                                                                                                                                                                        | none                                                                                         | `credits`                                                                                                                                     |
| `moonshot` (Kimi)                                                             | none                                                                                                                                                                                                              | `GET https://api.moonshot.ai/v1/users/me/balance` (**C**, Kimi docs)                                                                                                                                                                                                                                                                                                                                                                                      | none                                                                                         | `credits`                                                                                                                                     |
| `zai` (GLM coding plan)                                                       | none known                                                                                                                                                                                                        | `GET https://api.z.ai/api/monitor/usage/quota/limit` (**U** endpoint, community; **C** that the plan uses 5-hour and weekly windows, docs.z.ai)                                                                                                                                                                                                                                                                                                           | none                                                                                         | `rolling_5h`, `weekly`                                                                                                                        |
| `openai-api` (Codex or OpenCode with an API key)                              | `x-ratelimit-*` (**C**, OpenAI docs; `third-party/continue/core/llm/utils/retry.ts`)                                                                                                                              | none                                                                                                                                                                                                                                                                                                                                                                                                                                                      | none                                                                                         | `per_minute/*`                                                                                                                                |
| `qwen` (Qwen OAuth)                                                           | none; only a 429 "free allocated quota exceeded" (**U**)                                                                                                                                                          | none                                                                                                                                                                                                                                                                                                                                                                                                                                                      | none                                                                                         | `daily` from faults only                                                                                                                      |
| Amp; cloud agents (`CloudCodex`, `CloudCopilot`, `CloudCursor`, `CloudJules`) | unknown                                                                                                                                                                                                           | unknown                                                                                                                                                                                                                                                                                                                                                                                                                                                   | unknown                                                                                      | not collected in this initiative; listed as "no limit source"                                                                                 |

None of the usage endpoints is an inference call, so polling them costs no
tokens. Whether the providers count usage-endpoint calls against any rate
limit is **unconfirmed**. The scheduler's pacing (below) bounds the call
rate regardless.

### Refresh scheduler

Serves: AL-AREQ3, AL-AREQ7.

`AccountLimitsScheduler` lives in `crates/ah-rest-server/src/account_limits/scheduler.rs`.
It is spawned next to `RateLimitWakeWorker` in `server.rs` (the
`rate_limit_wake::RateLimitWakeWorker::new` site), so it runs in every
daemon and server. Its interval driver follows `spawn_periodic_sync` in
`crates/ah-server/src/vault_sync.rs`. Collectors that need the `ah` binary
(the browser collector) are injected through `ServerDependencies` by the
daemon runtime (`crates/ah-cli/src/daemon/runtime.rs`).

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
collectors = ["provider_api", "browser_page"]
browser-enabled = false
# Sync with a server from the [servers.<name>] catalog (see Multi-device).
sync-server = ""               # empty = no sync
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
  device, and at most 6 calls per minute per host.
- **Rate limits.** `Retry-After` (seconds or HTTP-date, RFC 9110 §10.2.3)
  or a 429 sets `backoff_until`. Without a header, the backoff is
  exponential: 5 min doubling, capped at 6 h. `consecutive_failures` is
  kept in `account_limit_collector_state`.
- **Signed out or invalid.** `SignedOut` or `Invalid` (401/403) records
  `signed_in = signed_out/invalid` in `account_credential_facts`. The
  scheduler then stops that collector for the account until the credential
  changes. It detects the change from the registry's modification time and
  the vault sync generation; it does not poll the provider to find out.
- **Drift.** `Drift` records `last_outcome = drift`, backs off 6 h, and
  surfaces as "collector needs update" on the dashboard.

**Manual refresh** (REST, CLI, the WebUI button) enqueues the account at the
head of the queue. It is still subject to `backoff_until` and to the global
cap. A refresh blocked by backoff answers with that reason and the time it
ends; it does not call. Manual refresh works when `refresh-enabled` is off.
Enabling refresh means enabling the _unattended_ part only; a manual
refresh is an explicit operator action.

**Never logs in.** No collector has access to the login drivers
(`login_driver.rs`) or to the escalation surfaces. The scheduler never calls
`RefreshOrchestrator`. This is a structural rule: `ah-credentials::account_limits`
must not depend on those modules, and AL5 enforces that with a
dependency-direction test.

### Multi-device synchronization

Serves: AL-AREQ5.

**Who observes.**

- The workstation daemon observes through its proxies, its scheduler and
  its sessions.
- Fleet executors observe through the per-session proxies of the sessions
  they run, and through agent output.
- The remote proxy (`llm-api-proxy serve-remote`) observes every proxied
  request of every device.
- Every observation carries `device_id`. On an enrolled executor that is its
  executor id. On a workstation it is its device identity
  ([Executor-Enrollment.md §2.4.3](Executor-Enrollment.md)). For the remote
  proxy it is `proxy:<registration id>`.

**Transport.**

- **Workstation daemon → server.** The daemon uses its existing server
  connection ([Remote-Mode.md §3.1](Remote-Mode.md),
  [Self-Hosted-Fleet.md §3.8](Self-Hosted-Fleet.md)). The credential comes
  from `server_access::resolve_server_access`: the stored `ah login`
  session, else the catalog entry's API key. The daemon calls:
  - `POST /api/v1/account-limits/observations:batch` with observations in
    `local_seq` order, since `last_acked_local_seq`;
  - `GET /api/v1/account-limits?changed_since=<cursor>` to pull the merged
    state, or a subscription to the server's SSE stream while it is
    connected.
- **Executor → server.** A new `ExecutorControl` pull-RPC method,
  `ReportAccountLimitObservations { executor_id, batch }`, on the executor's
  QUIC connection (`crates/ah-executor-control-proto/src/lib.rs`
  `PullRpcRequest`; Executor-Enrollment §6.3 says new executor traffic
  becomes `ExecutorControl` methods). The server answers with the
  cumulative ack. This is the append-ack contract of the event spool
  (`crates/ah-local-db/src/event_spool.rs`,
  `crates/ah-rest-server/src/gateway_event_ingest.rs`), applied to a small
  idempotent payload.
- **Remote proxy → server.** The same batch endpoint, with the proxy service
  token (sink (c) above).

**Batch payload.** Each element of the batch is `{observation_id, local_seq,
account_id, window or credential-facts fields, observed_at_raw_ms,
reset_basis}`. The batch carries `sent_at_ms`. A batch holds at most 500
observations. The server applies a batch in one transaction, and
acknowledges it only after commit. `observation_id` is unique, so a replayed
batch is a no-op.

**Clock skew.** For each batch, the server computes
`skew = received_at - sent_at_ms`. It keeps an exponentially smoothed value
per device in `account_limit_sync_cursors.clock_skew_ms`. The corrections:

- When `|skew| > 2 s`, the corrected `observed_at = observed_at_raw + skew`.
- `reset_at` values with `reset_basis = relative` get the same correction.
  Absolute provider timestamps (`resets_at`, `reset-at`) are left as they
  are, because the provider's clock produced them.
- An observation whose corrected `observed_at` lies more than 60 s in the
  server's future is stored in history, flagged `future_skew`, and never
  becomes the latest row.

**Merge rule** (the same function on the server and on every device:
`account_limits::merge::should_replace(current, incoming)`):

1. **Window instance first.** If both rows have `reset_at`, and they differ
   by more than 120 s, the one with the later `reset_at` wins. It belongs
   to a newer instance of the window. This stops a delayed batch from an
   offline executor from overwriting the current window with the previous
   one.
2. Otherwise, the later corrected `observed_at` wins.
3. On ties within 1 s: the higher source rank wins (`provider_api` >
   `proxy_body` > `proxy_header` > `browser_page` > `agent_output` >
   `legacy_accounts_toml`), then the lexically smaller `device_id`, then the
   smaller `observation_id`.

Usage within one window instance is **not** assumed to be monotonic: rolling
windows can decrease. So rule 2 compares times, never values. The same rule
applies to `account_credential_facts`, per `(account_id, device_id)`. Facts
are not merged across devices, because expiry is a per-device lineage
property. The dashboard shows the per-device rows, with the "this device"
row first.

**Offline.** A device that cannot reach its server:

- keeps collecting into its local store;
- shows its local latest windows, merged with the last server snapshot it
  pulled (rows observed elsewhere keep their `device_id` and their
  staleness);
- shows a banner "server unreachable since <time>".

On reconnect it pushes from `last_acked_local_seq + 1` and pulls since its
cursor. A device with no `sync-server` shows only local data and says so.

**Avoiding duplicate polling.** The scheduler computes due times from the
_merged_ windows (rule 5 of the adaptive interval). An account another
device observed recently is therefore not polled again. The recommended
setup enables `refresh-enabled` on one device per account: the one that
holds the account's browser profile, usually the workstation. Every device
records passively.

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

| Method and path                             | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /account-limits`                       | All accounts: `[{account_id, agent, name, limit_provider, plan_tier, signed_in, availability {state, available_at_ms, reason}, windows [{window_kind, scope, label, used_percent, used, limit_value, unit, status, reset_at_ms, window_seconds, observed_at_ms, freshness, source, source_detail, device_id}], credentials [{device_id, …facts…}], collectors [{collector, last_outcome, last_success_at_ms, next_due_at_ms, backoff_until_ms}], no_limit_source: bool}]`. Query: `provider`, `agent`, `sort=availability\|provider`, `changed_since` |
| `GET /account-limits/{account_id}`          | One account, in the same shape                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `GET /account-limits/{account_id}/history`  | History rows. Query: `window_kind`, `scope`, `since_ms`, `until_ms`, `limit` (≤ 5000)                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `GET /account-limits/events`                | SSE. First a `snapshot` event (the list), then `window_updated`, `credentials_updated`, `refresh_started`, `refresh_finished` (`{account_id, outcome}`), `sync_status`. Keep-alive every 15 s, as in `handlers/metrics.rs` `tokens_stream`                                                                                                                                                                                                                                                                                                            |
| `POST /account-limits/{account_id}/refresh` | Manual refresh. Body `{collectors?: [...], allow_browser?: bool}`. Answers `202 {refresh_id}`, or `409 {reason: "backoff", until_ms}`                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `POST /account-limits/refresh`              | Manual refresh of all accounts, under the same pacing                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `POST /account-limits/observations:batch`   | Ingest from devices and proxies (see Multi-device). Answers `{acked_through_seq}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

`account_id` is percent-encoded in paths (`claude%3Awork-a`).

**Wiring `/credentials` to the real registry.** AL10 adds
`RegistryCredentialsProvider`, an implementation of the existing
`CredentialsProvider` trait over `AccountRegistry`, the factor metadata
(`two_factor.rs`) and the browser-session metadata. Like the view types it
fills, it has no field for secret bytes. AL10 constructs it in
`DefaultServerDependencies::build` in place of the empty
`InMemoryCredentialsProvider`. The in-memory provider stays for tests.
`CredentialHealthView` gains an optional `limits_summary` field
(`availability` plus the worst window), so the Credentials page can link to
the dashboard.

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
- An agent session token reaches it only when the session's grant lists
  `account-limits`. That grant is not given by default.
- SDS5 accepts the WebUI cookie on data endpoints for `GET` and `HEAD` only.
  The two refresh `POST`s therefore need a decision; see
  [Open Questions](#open-questions). The proposal: accept the cookie on these
  two routes only when `Sec-Fetch-Site` is `same-origin` and the request
  carries `X-AH-Requested-With: webui`. A custom header forces a CORS
  preflight, which the daemon does not grant to other origins.
- `observations:batch` accepts only:
  - a validated REST credential bound to an enrolled device;
  - the QUIC executor identity (through the RPC, not REST);
  - a proxy service token with the `account-limits:write` scope;
  - on the daemon, the session listener's session token, for proxy sink
    (b). Such a session token may write observations only for the account
    bound to its session.

  The server takes `device_id` from the credential, never from the payload.

- On a multi-tenant server, every query is scoped to the caller's
  `(org_id, user)` through the existing tenant middleware.

**Secrets.** The response types have no field that can carry a token,
cookie or seed. `source_detail` is built from a fixed vocabulary
(header-family names, endpoint paths without query strings), never copied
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
trees. The syntax goes in [CLI/credentials.md](CLI/credentials.md):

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
                        (bounded by --timeout-seconds, default 120)
  --history <WINDOW>    Print history for one window kind (requires ACCOUNT);
                        --since <DURATION|RFC3339> bounds it
```

The default table has one row per account and one column per common window:

```text
ACCOUNT            PROVIDER        PLAN  5H          WEEKLY       OTHER            AVAILABLE    CREDENTIAL         AGE
claude:work-a      anthropic       max   72% ↺1h12m  41% ↺3d4h    opus 88% ↺3d4h   now          access ok, 6h      3m proxy
claude:work-b      anthropic       max   100% ↺22m   63% ↺5d1h    -                in 22m       access ok, 2h      1m proxy
codex:team-1       openai-chatgpt  pro   12% ↺4h40m  97% ↺18h     credits 50.00    now          refresh: not stated 28m api
gemini:alt         google-code-a.. std   -           -            2 buckets ≤35%   now          access expired     2h api (stale)
grok:main          xai             -     -           -            no limit source  unknown      session 9d         -
```

`↺` precedes the time until reset. A rolled-over window prints
`reset 14:05 (not observed since)`. Accounts that are signed out print
`signed out` under AVAILABLE. The account names and values above are
invented.

**Transport.** The command connects to the local daemon. If the daemon is
not running, it is started by the existing auto-daemonization path
([Auto-Daemonization.md](Auto-Daemonization.md)), and the command
authenticates with a GUI-scoped token minted over the control socket
(`MintUiCredential`; SDS5 says CLI reads arrive that way). If no daemon can
be reached, the command opens the daemon database read-only, prints the
stored state, and says "daemon not running; showing stored observations".

**`ah credentials refresh-usage`** stays as a compatibility alias for
`ah credentials status --refresh [ACCOUNT]`. Its foreground loop is removed.
The `--once` flag is accepted and ignored. A manual pass no longer requires
the opt-in
([issue](../issues/2026-10-21-cli-credentials-spec-omits-refresh-usage.org)).
`ah credentials verify --json` keeps its `usage` object, now read from the
store.

### WebUI dashboard

Serves: AL-AREQ1, AL-AREQ2, AL-AREQ4.

The dashboard has its own route, `webui/app/src/routes/portal/account-limits.tsx`,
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

- **Grouping and sorting.** Accounts are grouped by limit provider, then
  listed by account. A toggle sorts all accounts flat by soonest
  availability (see [Availability](#availability)). There are filters by
  provider and by state (available, limited, signed out, stale).
- **One card per account**, containing:
  - A **meter per window**, with label, percent bar and used/limit when
    known. A live countdown to `reset_at` ticks client-side every second
    and is re-based on each SSE update. The meter is colored by status.
    A rolled-over window shows "reset — not observed since" with a dashed
    presumed-0 bar.
  - **Credential expiry**: access, refresh, issued-token and session expiry,
    each with the severity of `expirySeverity` in `credentials-vm.ts`, which
    is reused. The signed-in state, plan tier and last verification. A
    factor list (kind, label, health; never a seed or code). Per-device rows
    collapse behind "N devices".
  - **Provenance**: the source (proxy, API, browser, agent output), the age
    with a freshness badge (fresh, stale), and the device. A collector
    problem shows as a note, for example "Collector needs update (drift)"
    or "Backoff until 14:20 (provider throttled)".
  - **Availability**: "Available now", "Available in 22m" or "Unknown
    (signed out)".
  - A **Refresh** button. It is disabled while a refresh runs and during
    backoff, with the reason. It shows the outcome when
    `refresh_finished` arrives.
  - A **"No limit source"** state for providers that expose none (for
    example Grok). This is not an error.
- **Live updates.** The page subscribes to the SSE stream and applies
  `window_updated` events in place. Polling every 60 s is the fallback when
  SSE is unavailable.
- **Sync status.** A header line reads "Merged from server <name>, last sync
  12s ago", or "Server unreachable since 13:02 — showing this device's
  data".
- **Link from the Credentials page.** Each account row on the existing page
  links to its card here, and shows `limits_summary`.
- **Sign-in notice.** A WebUI that has not signed in (`401
data-auth-required`) shows the same notice that the history sidebar shows
  (naming `ah webui --open`), not an empty list.

### Electron app

Serves: AL-AREQ4.

The Electron app loads the WebUI from its `ah webui` subprocess
(`electron-app/src/main/ah-webui-subprocess.ts`, `index.ts`). It therefore
shows the dashboard route with no separate rendering. The Electron-specific
work is:

- an application-menu and tray-menu entry "Account limits" that navigates
  the main window to the route;
- confirming that the existing `AhUiToken` header injection
  (`session.webRequest.onBeforeSendHeaders` for the GUI window's own web
  contents, in `electron-app/src/main/daemon-ui-token.ts`) covers the new data endpoint and its SSE stream;
- an optional native notification, when an account the operator pinned
  becomes available again or crosses 90 %. It is off by default and
  controlled by the same SSE events.

### Tests and fixtures

Serves: AL-AREQ1 to AL-AREQ7.

Provider endpoints are replaced by **fixture providers** in
`crates/ah-cred-test-server`, which is the M0 mock of
[Credential-Automation.md](Credential-Automation.md) and gains a
`usage` module. It serves, on loopback:

- `/api/oauth/usage` (Anthropic);
- `/backend-api/wham/usage` (ChatGPT);
- `/v1internal:loadCodeAssist` and `/v1internal:retrieveUserQuota` (Gemini);
- `/copilot_internal/user`;
- `/api/v1/key` (OpenRouter);
- `/user/balance` (DeepSeek);
- `/v1/users/me/balance` (Kimi);
- `/api/monitor/usage/quota/limit` (Z.ai);
- HTML fixture pages for claude.ai Settings > Usage, chatgpt.com and the
  Cursor dashboard, each including a "signed out" variant that redirects to
  a login page;
- inference endpoints that return the Anthropic unified and Codex header
  families on 200 responses, for the proxy tests.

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

Each item below needs a decision. The first five are design decisions,
proposed here and open to the developer. The sixth names facts that the
milestones must confirm before their parsers ship.

1. **Decision Needed (SDS owner): the WebUI cookie on the refresh `POST`s.**
   Should the WebUI cookie be accepted for the two refresh `POST`s?
   - Option A (proposed): yes, only with `Sec-Fetch-Site: same-origin` and
     the `X-AH-Requested-With` header.
   - Option B: the WebUI obtains a short-lived action token over an
     authenticated `GET`.
   - Option C: refresh is not offered in the WebUI, only in the Electron app
     and the CLI.
2. **Decision Needed: a setup token for `/api/oauth/usage`.** Should the
   Anthropic usage endpoint be called with a `claude setup-token`
   credential? It is unconfirmed whether that inference-scoped token is
   accepted. If it is not, Claude accounts that hold only a setup token rely
   on proxy headers and the browser page.
3. **Decision Needed: the `refresh-enabled` default.** It is off here,
   following the existing `credentials.usage-refresh.enabled` and the
   operator's "opt-in". Rank-2 collectors cost no tokens, so the developer
   may prefer it on for the provider-API collectors only, keeping the
   browser opt-in.
4. **Decision Needed: which device runs the scheduler.**
   - Option A (proposed): any device where it is enabled, made safe by
     merged-freshness skipping.
   - Option B: the server hands out a per-account collection lease. This is
     stricter, but it needs the server to be reachable before a device may
     collect.
5. **Decision Needed: detecting duplicate accounts.** Should the fact that
   two registry accounts are the same provider account be detected? This
   would use a digest of a stable provider identifier (the Anthropic
   organization id, the ChatGPT account id), computed in the collector and
   stored hashed. It is not specified here, because the digest of an
   email-like identifier is weakly reversible.
6. **Unconfirmed facts that gate parsers.** Each milestone resolves its own
   from a recorded response with the values replaced:
   - the scale of the Anthropic `-utilization` headers;
   - the response layout of `/api/oauth/usage`;
   - the period of the Gemini quota buckets;
   - the Copilot and Cursor endpoints;
   - the claude.ai and chatgpt.com in-page JSON paths;
   - the Z.ai quota endpoint.

## Planned Changes

All of this document is planned work. Milestones AL1-AL15 in
[2026-10-21-Account-Limits-Dashboard.milestones.org](../milestones/2026-10-21-Account-Limits-Dashboard.milestones.org)
implement it in dependency order:

1. storage and passive proxy recording (AL1-AL3);
2. credential facts (AL4);
3. the scheduler and the collectors (AL5-AL9);
4. REST and the CLI (AL10, AL11);
5. the WebUI (AL12) and Electron (AL13);
6. server synchronization (AL14, AL15).

As each milestone lands, the corresponding section here moves to
present-tense description, and the Implementation Status table is updated.
When the milestones complete, the following follow-ups apply:

- [Credentials-Management.md](Credentials-Management.md) § "Known Gaps" and
  § "`ah credentials refresh-usage`" are rewritten to point here.
- The ✓ for the local REST API in
  [Credential-Automation.md](Credential-Automation.md) § Implementation
  Status is corrected
  ([issue](../issues/2026-10-21-the-production-credentials-rest-api-serves-an-always-empty-in-memory-provider.org)).
- The stale `x-codex-*-reset-after-seconds` wording in that spec and in the
  `limit_reset.rs` module documentation is updated to `-reset-at`, which
  Codex sends today.
