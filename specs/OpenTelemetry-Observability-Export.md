---
title: Native OpenTelemetry (OTel) Span & Metric Export Bridge
status: Draft
last_updated: 2026-11-08
---

<!-- cspell:ignore forwardable rehydrator Langfuse llmobs Datadog Honeycomb OTLP otlp traceparent tracestate Mimir Arize datadoghq langfuse exemplars microdollar microdollars -->

# Native OpenTelemetry (OTel) Span & Metric Export Bridge

> **Status:** ◐ In progress — M1 (exporter core, W3C trace context
> propagation, telemetry secret shield) and M2 (LLM generation, wait and
> Active Proxy transaction spans) implemented; M3–M5 planned. Milestones M0–M5 in
> [2026-10-22-OpenTelemetry-Observability-Export.milestones.org](../milestones/2026-10-22-OpenTelemetry-Observability-Export.milestones.org).

## Overview

Agent Harbor already captures deep, high-resolution telemetry across every layer of
an autonomous coding run:

- **`crates/llm-api-proxy` and `crates/ah-active-proxy`** measure per-request
  upstream latency, credential-rotation wait time, rate-limit absorption wait time,
  normalized token usage (`ah_llm_cost::UsageBreakdown`), USD cost
  (`ah_llm_cost::PriceTable`), prompt-cache prefix fingerprints and miss reasons
  (`ah_llm_cost::CacheClassifier`), and deterministic tool-call output corrections
  (`ah_active_proxy::transaction`).
- **`crates/ah-recorder`** fuses PTY streams, command execution traces
  (`command_exec.rs`), CoW filesystem snapshots (`snapshots.rs`), safety-prompt gate
  decisions (`safety_prompt_gate.rs`), and native CLI turn boundaries
  (`event_fusion.rs`).
- **`crates/ah-analytics` and `crates/ah-rest-server`** compute session lifecycle
  timelines, prevented-halts counters (`prevented_halts.rs`), CPU/IO resource samples
  (`cpu_io.rs`), and session/project/global rollups.

However, all of this telemetry is locked inside Agent Harbor's internal SQLite/PostgreSQL
tables and `.ahr` binary recordings (`crates/llm-api-proxy/src/metrics/mod.rs` still
carries a stub `// TODO: Export metrics using Helicone telemetry`). Enterprise
platform, SRE, and FinOps teams that standardize on **Langfuse**, **Datadog LLM
Observability**, **Grafana Tempo / Prometheus**, or **Honeycomb** cannot correlate
Agent Harbor campaigns, sub-agent trees, prompt-cache misses, command executions, and
spend circuit-breakers inside their existing observability stack.

This specification defines Agent Harbor's **Native OpenTelemetry (OTel) Span & Metric
Export Bridge**:

1. **End-to-end distributed tracing (OTLP/gRPC and OTLP/HTTP)** linking `ah-server`
   campaign orchestration, `ah-recorder` session/turn/command/snapshot spans, and
   `llm-api-proxy` / `ah-active-proxy` LLM generation spans under a single W3C Trace
   Context (`traceparent`) tree.
2. **Standard OpenTelemetry `gen_ai.*` semantic conventions** enriched with first-class
   **Agent Harbor semantic attributes (`ah.*`)**: `ah.campaign_id`, `ah.milestone_id`,
   `ah.role`, `ah.sandbox_type`, `ah.snapshot_provider`,
   `ah.anti_halting.recoveries`, and `ah.cost.*`.
3. **Turnkey vendor presets** for **Langfuse**, **Datadog LLM Observability**,
   **Grafana Tempo / Prometheus**, and **Honeycomb** in `.agents/config.toml` and
   layered org configuration.
4. **Structural Outbound Secret Shielding before export**: every exported span
   attribute, prompt/completion event, and command trace passes through the
   `Outbound-Secret-Shielding` tokenizer and scanner _before_ entering the OTLP
   batch queue, guaranteeing that neither raw secrets nor rehydrated placeholders ever
   leak to an external observability SaaS.

### Related specifications

- [LLM-Request-Capture.md](LLM-Request-Capture.md) and
  [3rd-Party-Agents/Prompt-Caching.md](3rd-Party-Agents/Prompt-Caching.md):
  per-request timing, token normalization, cache classification, and cost calculation.
- [Active-Proxy.md](Active-Proxy.md):
  deterministic tool-call output validation and rewrite transactions.
- [AHR-Event-Fusion.md](AHR-Event-Fusion.md) and
  [Command-Execution-Tracing.md](Command-Execution-Tracing.md):
  recorder correlation of LLM calls, shell commands, and filesystem snapshots.
- [Session-Analytics.md](Session-Analytics.md) and
  [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md):
  derived session metrics, wait-time breakdown, and prevented-halts episodes.
- [Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md) and
  [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md):
  secret tokenization, trusted-session rehydration boundaries, and redaction rules.
- [Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md):
  hierarchical spend budgets and circuit-breaker trip events.
- [Logging-Guidelines.md](Logging-Guidelines.md):
  structured `tracing` field conventions across Agent Harbor crates.

---

## Goals

- **Unified multi-agent trace hierarchy**: Propagate W3C `traceparent` context from
  the root campaign/task in `ah-server` down to every spawned sub-session in
  `ah-recorder`, every LLM turn in `llm-api-proxy` / `ah-active-proxy`, and every
  traced shell command and CoW filesystem snapshot.
- **Standards-compliant `gen_ai.*` + `ah.*` schema**: Emit OpenTelemetry Semantic
  Conventions for Generative AI (`gen_ai.system`, `gen_ai.request.model`,
  `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, cache read/write token
  attributes) alongside Agent Harbor's operational attributes (`ah.campaign_id`,
  `ah.milestone_id`, `ah.role`, `ah.sandbox_type`, `ah.snapshot_provider`,
  `ah.anti_halting.recoveries`).
- **One-line vendor presets**: Provide tested, zero-boilerplate presets for
  **Langfuse**, **Datadog LLM Observability**, **Grafana Tempo / Prometheus**, and
  **Honeycomb**, plus generic OTLP/gRPC and OTLP/HTTP endpoints.
- **Guaranteed Outbound Secret Shielding on all exported telemetry**: Ensure that
  opt-in prompt/completion capture and command-trace attributes are scrubbed by the
  Outbound Secret Shielding engine (operating on the pre-rehydrated tokenized stream
  for LLM responses and scanning all recorder command/tool outputs) before any span
  leaves the host.
- **Non-blocking, bounded telemetry pipeline**: Never block an LLM stream, PTY read,
  or daemon RPC on a slow or unreachable OTLP collector; use bounded ring buffers
  with explicit drop counters and circuit-breaker backoff.

## Non-Goals

- **Replacing `.ahr` recordings or `ah-analytics` local SQLite/PostgreSQL stores**:
  Local `.ahr` files and the built-in TUI/WebUI Analytics screen remain always-on
  and self-contained with zero external dependencies. OTel export is an opt-in
  outbound bridge.
- **Exporting raw terminal ANSI byte streams over OTLP**: `.ahr` stores byte-exact
  PTY streams for terminal replay; OTel exports structured spans, semantic attributes,
  metrics, and (when explicitly opted in) shielded prompt/completion and command
  events.

---

## Architecture & Distributed Trace Hierarchy

```text
ah.campaign (ah-server / loop-driver)
 │  attributes: ah.campaign_id, ah.milestone_id, ah.org_id, ah.team_id
 ├─► ah.session (ah-recorder / ah-server)
 │    │  attributes: ah.session_id, ah.role="implementer", ah.sandbox_type="incus-vm",
 │    │              ah.snapshot_provider="zfs", ah.anti_halting.recoveries=2
 │    ├─► ah.turn #1 (ah-recorder native turn boundary)
 │    │    ├─► gen_ai.chat (llm-api-proxy / ah-active-proxy)
 │    │    │    │  attributes: gen_ai.system="anthropic", gen_ai.request.model="claude-sonnet-4-20250514",
 │    │    │    │              gen_ai.usage.input_tokens=14200, gen_ai.usage.output_tokens=680,
 │    │    │    │              ah.cost.usd=0.0184, ah.cost.cache_outcome="hit"
 │    │    │    ├─► ah.proxy.credential_wait (when rotation / wait-out occurs)
 │    │    │    └─► ah.active_proxy.transaction (when deterministic tool repair runs)
 │    │    ├─► ah.command_exec (ah-recorder command trace)
 │    │    │       attributes: process.executable.name="cargo", process.exit_code=0,
 │    │    │                   ah.snapshot.pre_id="snap-01", ah.snapshot.post_id="snap-02"
 │    │    └─► event: ah.anti_halting.recovery_confirmed (intervention_id, source)
 │    └─► ah.turn #2 ...
 └─► ah.session (ah.role="reviewer", ...)
```

### W3C Trace Context Propagation Across Process Boundaries

1. **`ah-server` -> Executor / `ah-recorder`**:
   When the `ah-server` daemon's task executor (`TaskExecutor` in
   `crates/ah-rest-server/src/executor.rs`) launches or relaunches a session —
   including a sub-session created by `spawnSession` / `create_sub_session` — it
   derives the session's context and exports it into the recorder supervisor's
   environment as `AH_TRACEPARENT=00-<trace_id>-<session_span_id>-01` (W3C Trace
   Context §3.2, <https://www.w3.org/TR/trace-context/>). The campaign is the root
   session of the spawn DAG, found by following each session's first parent. The
   128-bit `trace_id` and the 64-bit campaign and session `span_id`s are **derived**
   (SHA-256 of the campaign key or session id, truncated; `ah_otel::SessionTraceIds`)
   rather than minted and persisted: every launch of every session of one campaign —
   a sub-session spawned hours later, or a relaunch after a daemon restart — lands in
   the same trace without a stored id. The keys are random UUIDs/ULIDs, so derived
   ids stay unpredictable to anyone who does not know them, which is what W3C
   §3.2.2.3's randomness advice protects. (`RuntimeConfig` is the REST wire type and
   does not carry the context.)
2. **`ah-recorder` -> `llm-api-proxy` / `ah-active-proxy`**:
   The recorder (`ah agent record`) validates the inherited `AH_TRACEPARENT`
   (`ah_recorder::trace_context::SessionTrace`) and re-exports only its canonical form
   to the processes it launches, which include the `llm-api-proxy` capture wrapper; an
   invalid value is logged and dropped, never propagated. The proxy parents a
   request's `gen_ai.*` span under the context named by that request's internal
   `ah-traceparent` header (with `ah-tracestate`), and under the session context from
   `AH_TRACEPARENT` when the request carries none. A native turn's context is a child
   of the session span whose `span_id` is derived from the session span and the turn
   index (`SessionTrace::turn`), so the recorder and the proxy name the same `ah.turn`
   span; delivering the current turn to the proxy (over the recorder IPC / proxy
   notification socket, as the `ah-traceparent` value) lands with the recorder's turn
   spans in M3. The agent's own `traceparent`, if it sends one, belongs to the agent's
   tracing and is never used as a parent.
3. **Trace Context Isolation from Upstream LLM Providers**:
   Every trace-context request header — the internal `ah-traceparent` /
   `ah-tracestate` pair and the standard `traceparent` / `tracestate` pair — is
   **stripped before the request is forwarded to the upstream LLM provider**
   (Anthropic, OpenAI, Gemini, a local inference backend, etc.) on both capture paths:
   `forwardable_client_headers` in `proxy.rs` (explicit base URL) and
   `should_forward_request_header` in `mitm.rs` (transparent TLS MITM). Neither Agent
   Harbor's trace ids nor the agent's own reach a model provider.

---

## Semantic Conventions: `gen_ai.*` and `ah.*`

### Span Kinds and Attributes

#### 1. LLM Generation Spans (`llm-api-proxy` & `ah-active-proxy`)

Span name: `"{gen_ai.operation.name} {gen_ai.request.model}"` (e.g.,
`"chat claude-sonnet-4-20250514"` or `"responses gpt-5.4"`), `SpanKind::Client`.

| Attribute                                  | Type       | Source in Agent Harbor                                                                               |
| ------------------------------------------ | ---------- | ---------------------------------------------------------------------------------------------------- |
| `gen_ai.operation.name`                    | `string`   | `"chat"`, `"responses"`, `"text_completion"` from `UsageDialect` (`crates/ah-llm-cost/src/usage.rs`) |
| `gen_ai.system`                            | `string`   | `"anthropic"`, `"openai"`, `"gemini"`, `"xai"`, `"github_copilot"`, `"cursor"`, `"openrouter"`       |
| `gen_ai.request.model`                     | `string`   | Requested model ID from captured request body                                                        |
| `gen_ai.response.model`                    | `string`   | Actual model ID returned by upstream provider                                                        |
| `gen_ai.response.id`                       | `string`   | Provider response ID (`msg_...`, `resp_...`, `chatcmpl-...`)                                         |
| `gen_ai.response.finish_reasons`           | `string[]` | `["stop"]`, `["tool_calls"]`, `["end_turn"]`, `["max_tokens"]`                                       |
| `gen_ai.usage.input_tokens`                | `int64`    | Total input tokens (`uncached_input + cache_read + cache_write`) from `UsageBreakdown`               |
| `gen_ai.usage.output_tokens`               | `int64`    | Total output + reasoning tokens from `UsageBreakdown::output`                                        |
| `gen_ai.usage.cache_read.input_tokens`     | `int64`    | `UsageBreakdown::cache_read`                                                                         |
| `gen_ai.usage.cache_creation.input_tokens` | `int64`    | `cache_write_5m + cache_write_1h + cache_write_default`                                              |
| `ah.llm.usage.uncached_input_tokens`       | `int64`    | `UsageBreakdown::uncached_input`                                                                     |
| `ah.llm.usage.cache_write_5m_tokens`       | `int64`    | `UsageBreakdown::cache_write_5m`                                                                     |
| `ah.llm.usage.cache_write_1h_tokens`       | `int64`    | `UsageBreakdown::cache_write_1h`                                                                     |
| `ah.cost.usd`                              | `double`   | Total request cost in USD from `ah_llm_cost::PriceTable::cost` (omitted when unpriced)               |
| `ah.cost.microdollars`                     | `int64`    | Exact microdollar cost (`1 USD = 1_000_000`)                                                         |
| `ah.cost.cache_outcome`                    | `string`   | `"hit"`, `"partial"`, `"miss"`, or `"uncached"` from `ah_llm_cost::CacheClassifier`                  |
| `ah.cost.miss_reason`                      | `string`   | `"cold_start"`, `"prefix_changed"`, `"expired"`, `"lookback_overflow"`, `"unexplained"`, `"unknown"` |
| `ah.proxy.wait_ms`                         | `int64`    | `LlmApiCallData::proxy_wait_ms` (credential rotation + rate-limit absorb wait)                       |
| `ah.proxy.model_wait_ms`                   | `int64`    | `LlmApiCallData::model_wait_ms` (pure upstream provider latency)                                     |
| `ah.proxy.credential_account`              | `string`   | Account alias (or hashed ID when `hash_account_names = true`)                                        |
| `ah.active_proxy.status`                   | `string`   | `"passthrough"`, `"validated"`, `"corrected"`, `"rolled_back"` from `ah-active-proxy`                |
| `ah.active_proxy.rule_id`                  | `string`   | Correction rule ID when `ah-active-proxy` applied a deterministic repair                             |

Which exchanges emit the span: every inference request on the explicit base-URL path
(`proxy.rs`), and on the transparent MITM (`mitm.rs`) every inference request over
HTTP/1.1 or HTTP/2 and every turn of an OpenAI Responses WebSocket (Codex's
transport). A WebSocket turn is one `response.create` and the server events up to
its `response.completed`; its span starts at the `response.create`, parented like
the HTTP paths under the upgrade request's `ah-traceparent`, else the session, and
ends at `response.completed`. A turn the socket abandons (closed, or followed by
another `response.create`) is exported as a failed span without usage.

How the attributes are computed (`crates/llm-api-proxy/src/metrics/mod.rs`,
`export_llm_span`, called by every capture path when the exchange completes):

- `gen_ai.system` comes from the provider host the agent addressed on the MITM path
  (`*.anthropic.com` → `anthropic`, `*.openai.com` / `*.chatgpt.com` → `openai`,
  `*.googleapis.com` → `gemini`, `*.x.ai` → `xai`, `*.githubcopilot.com` →
  `github_copilot`, `*.cursor.sh` / `*.cursor.com` → `cursor`, `openrouter.ai` →
  `openrouter`), else from the provider that bills the request's dialect.
- `gen_ai.response.finish_reasons` collects every finish reason the response
  reports: Anthropic `stop_reason`, Chat `choices[].finish_reason`, Gemini
  `candidates[].finishReason`, and for an OpenAI Responses object its
  `incomplete_details.reason`, else its terminal `status`.
- Token and cost attributes are set only when the response reported usage.
  The cost is priced on the served model (`gen_ai.response.model`, else the
  requested one) on the current date. `ah.cost.microdollars` is
  `round(ah.cost.usd × 1,000,000)`, the spend ledger's rule
  ([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md)). An unpriced model omits
  both cost attributes; it never reports `0.0`.
- `ah.cost.cache_outcome` and `ah.cost.miss_reason` come from one
  `CacheClassifier` per prompt-cache stream (one agent session: the MITM process, or
  one base-URL session key), fed each exchange in completion order.
  `ah.cost.miss_reason` is set only on a `miss`; `unknown` means the request body
  could not be observed (for example a compressed body).
- `ah.proxy.wait_ms` is the sum of the request's absorbed waits and
  `ah.proxy.model_wait_ms` the rest of its latency.
- With `hash_account_names = true`, `ah.proxy.credential_account` is `sha256:`
  followed by the first 16 hex digits of the SHA-256 of the account alias.

##### Child spans of an LLM generation span

- **`ah.proxy.credential_wait` / `ah.proxy.rate_limit_wait`** (`SpanKind::Internal`):
  one per wait the proxy absorbed inside the request, covering the wait's wall-clock
  interval, with `ah.wait_phase` (`proxy_credential` / `proxy_rate_limit`) and
  `ah.proxy.wait_ms`. A credential wait is a credential switch or refresh; a
  rate-limit wait is a held 429/529/overload or an account limit waited out.
- **`ah.active_proxy.transaction`** (`SpanKind::Internal`): one per item transaction
  the Active Proxy runs, from the start of the decision pipeline to the settle (its
  duration is the correction latency). `crates/ah-active-proxy` (feature `otel`,
  `telemetry::settle_item_traced`) starts it as a child of the exchange's LLM span
  and returns it to the proxy, whose emitter scrubs and queues it. A session whose
  Active Proxy mode is `off` runs no transaction and emits no such span. Attributes:
  - `ah.active_proxy.status`: `corrected` (a committed correction was delivered),
    `validated` (every stage accepted the item unchanged), `passthrough` (`observe`
    mode delivered the original although a stage proposed a correction or a block),
    `rolled_back` (an ambiguous or unrepairable item, or an engine failure: every
    candidate was discarded and the original delivered), `blocked` (nothing of the
    item was delivered) or `discarded` (the agent disconnected);
  - `ah.active_proxy.decision`: the engine decision (`unchanged`, `would_correct`,
    `corrected`, `ambiguous`, `invalid_unrepairable`, `blocked`, `engine_error`);
  - `ah.active_proxy.rule_id` and `ah.active_proxy.rule_revision`: the rule of the
    last proposal a stage applied, when one did;
  - `ah.active_proxy.pipeline_revision`.

  The span carries no item content, digest or identifier.

#### 2. Session, Campaign, Command, and Snapshot Spans (`ah-recorder` & `ah-server`)

Every span emitted by `ah-server`, `ah-recorder`, and `llm-api-proxy` carries the
common resource and session context attributes:

| Attribute                        | Type     | Description & Source                                                                                                                               |
| -------------------------------- | -------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah.org_id`                      | `string` | Organization ID (`TenantId`)                                                                                                                       |
| `ah.team_id`                     | `string` | Team / department ID (`TeamId`, omitted when org-level)                                                                                            |
| `ah.campaign_id`                 | `string` | Task / campaign ID (`task_id` / `LoopDriver.campaign_id`)                                                                                          |
| `ah.milestone_id`                | `string` | Active milestone ID (e.g., `"M3"`, `"AL2"`) when running a milestone campaign                                                                      |
| `ah.session_id`                  | `string` | Canonical session ID                                                                                                                               |
| `ah.parent_session_id`           | `string` | Parent session ID for sub-sessions spawned via `spawnSession`                                                                                      |
| `ah.role`                        | `string` | Agent role (`"implementer"`, `"reviewer"`, `"manager"`, `"researcher"`, `"verifier"`)                                                              |
| `ah.agent.harness`               | `string` | Underlying CLI harness (`"claude"`, `"codex"`, `"gemini"`, `"cursor"`, `"opencode"`, `"grok"`)                                                     |
| `ah.sandbox_type`                | `string` | Active isolation posture (`"incus-vm"`, `"lima-vm"`, `"linux-sandbox"`, `"macos-seatbelt"`, `"windows-sandbox"`, `"unrestricted"`)                 |
| `ah.snapshot_provider`           | `string` | CoW filesystem snapshot backend (`"agentharborfs-fskit"`, `"agentharborfs-fuse"`, `"agentharborfs-winfsp"`, `"zfs"`, `"btrfs"`, `"git"`, `"none"`) |
| `ah.anti_halting.recoveries`     | `int64`  | Cumulative prevented-halts count on the session (`PreventedHaltsDerivation`)                                                                       |
| `ah.snapshot.pre_id` / `post_id` | `string` | Pre-command and post-command snapshot identifiers on `ah.command_exec` spans                                                                       |
| `ah.snapshot.reclaimable_bytes`  | `int64`  | Reclaimable CoW bytes reported by `SnapshotUsage`                                                                                                  |

### OpenTelemetry Metrics

`crates/ah-analytics` and `crates/llm-api-proxy` export the following OTel metrics
over OTLP (and optional Prometheus `/metrics` scrape on the daemon/server):

| Metric Name                        | Instrument              | Unit         | Attributes                                                                                                                                                      |
| ---------------------------------- | ----------------------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gen_ai.client.token.usage`        | `Histogram` / `Counter` | `{token}`    | `gen_ai.system`, `gen_ai.request.model`, `gen_ai.token.type` (`input`, `output`, `cache_read`, `cache_write_5m`, `cache_write_1h`), `ah.role`, `ah.campaign_id` |
| `gen_ai.client.operation.duration` | `Histogram`             | `s`          | `gen_ai.system`, `gen_ai.request.model`, `ah.wait_phase` (`model`, `proxy_credential`, `proxy_rate_limit`)                                                      |
| `ah.llm.cost.usd`                  | `Counter`               | `By` / `USD` | `gen_ai.system`, `gen_ai.request.model`, `ah.role`, `ah.campaign_id`, `ah.team_id`                                                                              |
| `ah.prevented_halts.count`         | `Counter`               | `{recovery}` | `ah.recovery.source` (`proxy_credential_rotation`, `proxy_rate_limit_absorb`, `anti_halting_resume`, `dispatcher_restart`, `manager_reply`), `ah.role`          |
| `ah.spend.budget.utilization`      | `Gauge`                 | `1` (ratio)  | `ah.spend.scope`, `ah.spend.window`, `ah.spend.unit`                                                                                                            |
| `ah.session.cpu.utilization`       | `Gauge`                 | `1`          | `ah.session_id`, `ah.role`, `ah.sandbox_type`                                                                                                                   |
| `ah.session.io.bytes`              | `Counter`               | `By`         | `ah.session_id`, `ah.io.direction` (`read`, `write`)                                                                                                            |
| `ah.otel.exporter.dropped_items`   | `Counter`               | `{item}`     | `ah.otel.signal` (`spans`, `metrics`), `ah.otel.reason` (`queue_full`, `timeout`, `upstream_error`)                                                             |

---

## Outbound Secret Shielding Guarantee

Observability exports are an **outbound egress channel to third-party SaaS**. A
developer debugging a session in Langfuse or Datadog must never find that a local
`.env` secret, database password, SSH private key, or OAuth bearer token was
shipped to an external telemetry vendor.

### Structural Rules

1. **Metadata-only by default (`include_prompts = false`, `include_command_output = false`)**:
   By default, OTel spans carry timing, token counts, cost, cache outcomes, model
   names, exit codes, snapshot IDs, and prevented-halt metadata — **never** prompt
   text, completion text, tool-call JSON bodies, or command stdout/stderr.
2. **Pre-rehydration tap in `llm-api-proxy`**:
   As defined in [Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md), in a
   `trusted-session` the proxy replaces real secrets with placeholders on the way
   upstream (`secret -> placeholder`) and rehydrates placeholders back to real
   secrets on the response stream delivered to the local agent (`placeholder ->
real secret`). When `include_prompts = true` is enabled:
   - Request prompt events (`gen_ai.content.prompt`) are captured **after**
     `request_shield.rs` replaces known secrets and pattern matches with stable
     placeholders (`[AH_TKN_<hex>]`, the session placeholder format of
     [Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md)).
   - Response completion events (`gen_ai.content.completion`) are captured **before**
     `response_rehydrate.rs` restores placeholders to plaintext secrets — by a
     `ResponseContentTap` that the MITM's agent-facing transform feeds with every
     provider byte ahead of the rehydrator — and are additionally scanned by the
     secret shield in case the model generated or echoed an unshielded credential
     pattern.
3. **Mandatory shield pass on `ah-recorder` and `ah-server` spans**:
   Every span — command execution spans (`ah.command_exec` argv, cwd, environment
   keys), session error messages and LLM spans alike — passes through
   `ah_otel::shield::scrub_telemetry_attributes` before it is queued:
   `ah_otel::TelemetryEmitter::emit` is the only way into the export queue and always
   scrubs first. The scrubber applies, to the span name, every string attribute,
   every event attribute and the status message:
   - the session's secret scanners: the known secret values (Aho-Corasick, replaced
     by the **same placeholder the provider saw**; for the proxy,
     `crates/llm-api-proxy/src/secret_shielding.rs` `telemetry_shield`) and the
     shared signature / high-entropy detectors (`ah_credentials::secret_patterns`,
     replaced by `[REDACTED]`; existing `[AH_TKN_…]` placeholders are left intact).
     The pattern pass always runs for telemetry, whatever the session's `patterns`
     flag;
   - the built-in URL credential stripper (`https://user:token@host` ->
     `https://[REDACTED]@host`), which needs no session state and runs even when the
     session's shield failed.
   - Before scanning, content attributes and events the session did not opt into
     (`include_prompts`, `include_tool_arguments`, `include_command_args`,
     `include_command_output`) are removed: the default export is metadata-only.
   - Stamps `ah.secret_shield.redactions_applied = <count>` on any span where one or
     more secret tokens were scrubbed.
   - **Fail-closed invariant**: If the secret-shielding engine fails to initialize
     for a session that requests any content (`include_prompts`,
     `include_tool_arguments`, `include_command_args` or `include_command_output`),
     content attributes and events are suppressed on all of its exported spans and
     `ah.secret_shield.content_suppressed = true` is set on each. Metadata is still
     exported.

---

## Turnkey Vendor Presets & Configuration

Configuration lives under `[telemetry.otel]` in `.agents/config.toml` (and layered
org/team DB configuration).

```toml
[telemetry.otel]
enabled = true
# Turnkey preset: "langfuse" | "datadog" | "grafana" | "honeycomb" | "custom"
preset = "langfuse"

# Protocol: "otlp-http" (default for langfuse/datadog/honeycomb) | "otlp-grpc"
protocol = "otlp-http"

# Optional endpoint override (defaults to the selected preset's canonical URL).
endpoint = "https://cloud.langfuse.com/api/public/otel"

# Authentication credentials — always resolved from env vars or secret files,
# never committed in plaintext in repo config (enforced by config loader).
public_key_env = "LANGFUSE_PUBLIC_KEY"
secret_key_env = "LANGFUSE_SECRET_KEY"
# Also accepted: public_key_file / secret_key_file / api_key_env / api_key_file,
# and headers_env = { "<header>" = "<ENV_VAR>" } for the custom preset.

# Service and environment tags attached to OTel Resource.
service_name = "agent-harbor"
environment = "production"

# Content export controls (all default to false; always gated by Outbound Secret Shielding).
include_prompts = false
include_tool_arguments = false
include_command_args = true
include_command_output = false
hash_account_names = true

# Batch processor & backpressure tuning.
max_queue_size = 4096
max_export_batch_size = 512
scheduled_delay_ms = 2000
export_timeout_ms = 5000
```

### Delivery to the Proxy Processes

A process that resolves the layered configuration hands the `[telemetry.otel]` table
to the `llm-api-proxy` processes it launches in the `AH_TELEMETRY_OTEL` environment
variable, as JSON. The variable holds no secret: credentials remain environment
references, which the proxy resolves from its own environment. Each proxy entry point
(`proxy`, `raw-tls-mitm` and `raw-tls-mitm-launch`) validates the table and, when
it is enabled, starts its own exporter. The transparent-capture wrapper uses its
session's secret shield as the telemetry scanner and flushes the exporter, bounded,
when the agent exits. A table that fails validation or names an unset variable is
logged and the proxy runs without export, because telemetry must never stop an
agent's traffic. Loading the table from layered configuration in `ah-cli`,
`ah-server` and the recorder, installing their exporters and exporting
`AH_TELEMETRY_OTEL` to the processes they launch lands with the exporter lifecycle
in M4.

### Configuration Validation (fail-closed)

`ah_config_types::telemetry::OtelConfig::validate` refuses the table — whether or not
`enabled` is set, because a committed secret is in the repository either way — when:

- a credential is written inline: `api_key`, `secret_key`, `public_key`, `headers`,
  `token`, `password`, `authorization`, or any other key ending in `_key`, `_token`,
  `_secret` or `_password`. The error names the key and its reference form
  (`<key>_env` / `<key>_file`, or `headers_env`);
- `endpoint` carries URL user-info (`https://user:secret@host`), is not an `http` /
  `https` URL, or is missing for an enabled `custom` preset;
- any other key is unknown (a misspelled `*_env` must not silently disable
  authentication), an `*_env` value is not an environment variable name, a
  `headers_env` key is not an HTTP header name, or a batch setting is out of range
  (`max_queue_size >= 1`, `1 <= max_export_batch_size <= max_queue_size`, positive
  delays).

A referenced environment variable that is unset when the exporter starts is an error
naming the variable.

### Exporter Pipeline

`ah_otel::ExportPipeline` is the process-wide exporter. Enqueueing takes a short mutex
and never waits on I/O; the queue holds at most `max_queue_size` spans and evicts the
**oldest** when full (`ah.otel.reason = "queue_full"`). Export runs on a dedicated
thread with its own runtime, in batches of at most `max_export_batch_size` every
`scheduled_delay_ms` (sooner when a full batch waits), over OTLP/HTTP (binary protobuf,
`POST <endpoint>/v1/traces` and `/v1/metrics`) or OTLP/gRPC
(<https://opentelemetry.io/docs/specs/otlp/>). A failed batch is dropped and counted
(`upstream_error`, or `timeout` past `export_timeout_ms`), and the worker backs off
exponentially (from `scheduled_delay_ms`, capped at 60 s) while the queue keeps
absorbing and dropping; the next accepted export ends the back-off.
`ah.otel.exporter.dropped_items` is exported as a cumulative, monotonic OTLP `Sum`
whenever it changed.

### Preset Behavior Matrix

| Preset          | Default Protocol & Endpoint                                                                            | Auth Header Wiring                                                                                | Vendor-Specific Attribute Mappings                                                                                                                                                                                                           |
| --------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`langfuse`**  | `otlp-http` `https://cloud.langfuse.com/api/public/otel` (or `LANGFUSE_HOST` + `/api/public/otel`)     | `Authorization: Basic base64(<public_key>:<secret_key>)` from `public_key_env` / `secret_key_env` | Maps `ah.campaign_id` -> `langfuse.session.id`, `ah.role` & `ah.milestone_id` -> `langfuse.trace.tags`, `ah.cost.usd` -> `langfuse.cost.total`, and formats `gen_ai.content.prompt` / `completion` events for Langfuse Generation rendering. |
| **`datadog`**   | `otlp-http` `http://127.0.0.1:4318` (local DD Agent) or `https://otlp.datadoghq.com` (`DD_SITE` aware) | `dd-api-key` from `api_key_env` (`DD_API_KEY`) when direct intake is used                         | Sets `dd.llmobs.ml_app` from `service_name`, maps `ah.campaign_id` -> `dd.session_id`, `ah.role` -> `dd.llmobs.agent_role`, and populates `gen_ai.*` span attributes for Datadog LLM Observability trace explorer.                           |
| **`grafana`**   | `otlp-grpc` `http://127.0.0.1:4317` or Grafana Cloud OTLP gateway                                      | `Authorization: Basic ...` or `X-Scope-OrgID` (from `tenant_id` / `GRAFANA_INSTANCE_ID`)          | Attaches `trace_id` exemplars to `gen_ai.client.token.usage`, `ah.llm.cost.usd`, and `ah.prevented_halts.count` metric histograms/counters so Grafana Prometheus panels jump straight to Tempo traces.                                       |
| **`honeycomb`** | `otlp-http` `https://api.honeycomb.io`                                                                 | `x-honeycomb-team` (from `api_key_env` / `HONEYCOMB_API_KEY`) and optional `x-honeycomb-dataset`  | Flattens high-cardinality bubble-up dimensions (`ah.campaign_id`, `ah.milestone_id`, `ah.session_id`, `ah.cost.miss_reason`, `ah.active_proxy.rule_id`, `ah.snapshot_provider`) for BubbleUp anomaly detection.                              |
| **`custom`**    | User-specified `endpoint` and `protocol` (`otlp-grpc` or `otlp-http`)                                  | Custom `headers_env` map                                                                          | Pure OpenTelemetry `gen_ai.*` and `ah.*` semantic conventions with zero vendor aliases.                                                                                                                                                      |

### CLI Diagnostic Surface

- `ah telemetry status [--json]`: Shows active OTel preset, resolved endpoint, queue
  depth, exported span/metric counts, dropped-item count, and secret-shield redaction
  count.
- `ah telemetry test-export`: Sends a synthetic self-test trace (`ah.campaign` ->
  `ah.session` -> `gen_ai.chat` with a canary secret in its prompt attribute) through
  the full Outbound Secret Shielding + OTLP exporter pipeline, verifying both upstream
  connectivity (`200 OK`) and that the canary secret was replaced with its
  `[REDACTED]` placeholder before serialization.
