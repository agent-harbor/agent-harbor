---
title: Native OpenTelemetry (OTel) Span & Metric Export Bridge
status: Draft
last_updated: 2026-11-14
---

<!-- cspell:ignore cutime cstime semconv forwardable rehydrator Langfuse llmobs Datadog Honeycomb OTLP otlp traceparent tracestate Mimir Arize datadoghq langfuse exemplars microdollar microdollars orgid ahcanary glc XDG LOCALAPPDATA honeycombio -->

# Native OpenTelemetry (OTel) Span & Metric Export Bridge

> **Status:** ◐ In progress — M1 (exporter core, W3C trace context
> propagation, telemetry secret shield), M2 (LLM generation, wait and
> Active Proxy transaction spans) and M3 (recorder session/turn/command
> spans with snapshot association, the turn hand-off to the proxy, OTLP
> metrics and the analytics bridge) and M4 (vendor presets, the
> `ah telemetry status` and `test-export` commands, backpressure, and the
> per-process exporter lifecycle loaded from layered configuration)
> implemented; M5 (the REST and WebUI health surface, the `ah.campaign`
> span, and the end-to-end multi-agent campaign trace verified at an OTLP
> collector) implemented; M6 (the export settings honoured only from trusted
> layers) implemented. Three things this specification describes are not
> yet in production traces, or not yet shown to be. They were dropped from M5's verification by operator
> decision on 2026-11-12, and are tracked by open issues: the Active Proxy's
> `ah.active_proxy.transaction` spans (the Active Proxy is not in
> `llm-api-proxy`'s request path until
> [Active-Proxy milestone M5](../milestones/Active-Proxy.milestones.org);
> `issues/2026-11-14-no-production-trace-carries-an-active-proxy-transaction-span.org`),
> credential rotation in a REST session's trace
> (`issues/2026-11-10-credential-rotation-never-reaches-a-rest-sessions-trace.org`)
> and snapshot ids on a REST session's `ah.command_exec` spans
> (`issues/2026-11-14-no-test-shows-a-rest-sessions-command-spans-carry-snapshot-ids.org`).
> M7 (the recorder samples its session's CPU and I/O, on Linux, the
> producer of `ah.session.cpu.utilization` and `ah.session.io.bytes`)
> implemented. The campaign is complete: milestones M0–M7, all completed, in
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
   **Grafana Tempo / Prometheus**, and **Honeycomb** in the user's or system
   configuration and layered org configuration (a repository's
   `.agents/config.toml` may switch export on or off and narrow its content,
   never choose the endpoint or credentials; see "Trusted-layer export
   settings").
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
ah.campaign (ah-server's REST executor)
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
   128-bit `trace_id` and the 64-bit campaign `span_id` are **derived** from the
   campaign key, and the session `span_id` from the session id and its execution
   epoch (SHA-256, truncated; `ah_otel::SessionTraceIds`), rather than minted and
   persisted: every launch of every session of one campaign — a sub-session spawned
   hours later, or a relaunch after a daemon restart — lands in the same trace without
   a stored id, and each execution of a session has span ids of its own, because the
   [execution epoch](Agent-Session-Supervision.md) advances on every relaunch. The keys are random UUIDs/ULIDs, so derived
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
   span. The recorder delivers its current turn to the proxy over the proxy
   notification socket: on every notification connection (the capture's socket, or
   the recorder's sink a sandboxed capture connects to) it writes an
   `ExpectedEventResponse::TurnContext` frame — the turn's `traceparent`, the value an
   `ah-traceparent` header would carry — when the connection attaches and again
   whenever a turn opens (`ah_recorder::telemetry::deliver_turns`). The proxy reads the
   client's frames beside its notification stream and keeps the latest valid context
   (`llm_api_proxy::otel::RecorderTurn`); an invalid value is logged and never adopted,
   and an oversized or undecodable frame ends the reading of that client's frames, not
   its notifications. A request's span parents under, first match wins: its
   `ah-traceparent` header, the recorder's current turn, the session context. The
   turn is delivered whether or not the recorder exports, so the proxy's spans name
   the same `ah.turn` either way. The agent's own `traceparent`, if it sends one,
   belongs to the agent's tracing and is never used as a parent.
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
  Only the base-URL proxy rotates credentials; the transparent capture every
  REST session uses does not, and no REST launch puts the base-URL proxy in a
  session's trace, so no REST session's trace carries an
  `ah.proxy.credential_wait` span yet
  (`issues/2026-11-10-credential-rotation-never-reaches-a-rest-sessions-trace.org`).
- **`ah.active_proxy.transaction`** (`SpanKind::Internal`): one per item transaction
  the Active Proxy runs, from the start of the decision pipeline to the settle (its
  duration is the correction latency). `crates/ah-active-proxy` (feature `otel`,
  `telemetry::settle_item_traced`) starts it as a child of the exchange's LLM span
  and returns it to the proxy, whose emitter scrubs and queues it. A session whose
  Active Proxy mode is `off` runs no transaction and emits no such span.
  `llm-api-proxy` does not run the Active Proxy yet — that integration is
  [Active-Proxy milestone M5](../milestones/Active-Proxy.milestones.org) — so no
  production trace carries this span until it lands
  (`issues/2026-11-14-no-production-trace-carries-an-active-proxy-transaction-span.org`).
  Attributes:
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

| Attribute                        | Type     | Description & Source                                                                                                                                         |
| -------------------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah.org_id`                      | `string` | Organization ID (`TenantId`)                                                                                                                                 |
| `ah.team_id`                     | `string` | Team / department ID (`TeamId`, omitted when org-level)                                                                                                      |
| `ah.campaign_id`                 | `string` | Campaign key: the root session id of the spawn DAG (§ "W3C Trace Context Propagation Across Process Boundaries"; the campaign key of `AH_TELEMETRY_SESSION`) |
| `ah.task_id`                     | `string` | Task ID; the key the spend ledger records as `campaign_id` ([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md) § "Database Tables")                      |
| `ah.milestone_id`                | `string` | Active milestone ID (e.g., `"M3"`, `"AL2"`) when running a milestone campaign                                                                                |
| `ah.session_id`                  | `string` | Canonical session ID                                                                                                                                         |
| `ah.parent_session_id`           | `string` | Parent session ID for sub-sessions spawned via `spawnSession`                                                                                                |
| `ah.role`                        | `string` | Agent role (`"implementer"`, `"reviewer"`, `"manager"`, `"researcher"`, `"verifier"`)                                                                        |
| `ah.agent.harness`               | `string` | Underlying CLI harness (`"claude"`, `"codex"`, `"gemini"`, `"cursor"`, `"opencode"`, `"grok"`)                                                               |
| `ah.sandbox_type`                | `string` | Active isolation posture (`"incus-vm"`, `"lima-vm"`, `"linux-sandbox"`, `"macos-seatbelt"`, `"windows-sandbox"`, `"unrestricted"`)                           |
| `ah.snapshot_provider`           | `string` | CoW filesystem snapshot backend (`"agentharborfs-fskit"`, `"agentharborfs-fuse"`, `"agentharborfs-winfsp"`, `"zfs"`, `"btrfs"`, `"git"`, `"none"`)           |
| `ah.anti_halting.recoveries`     | `int64`  | Cumulative prevented-halts count on the session (`PreventedHaltsDerivation`)                                                                                 |
| `ah.snapshot.pre_id` / `post_id` | `string` | Pre-command and post-command snapshot identifiers on `ah.command_exec` spans                                                                                 |
| `ah.snapshot.reclaimable_bytes`  | `int64`  | Reclaimable CoW bytes reported by `SnapshotUsage`                                                                                                            |

##### Recorder spans (`crates/ah-recorder`, `telemetry.rs`)

The recorder (`ah agent record`) emits three span kinds through its session's
`TelemetryEmitter` (`ah_recorder::telemetry::RecorderTelemetry`), all `SpanKind::Internal`:

- **`ah.session`**: the recorded session, from recorder start to session end. Its
  context is the session context of `AH_TRACEPARENT` (a recorder handed an exporter
  without one starts its own trace). Its parent is the `ah.campaign` span when the
  launcher supplies the campaign key (the root session of the spawn DAG) and that key
  derives this trace's id; otherwise it has no parent. At session end it carries the
  cumulative `ah.anti_halting.recoveries`.
- **`ah.turn`**: one native turn, a child of the session span with the derived turn
  context (`SessionTrace::turn`) and `ah.turn.index` (from 1). The turn model is
  [Session-Analytics.md](Session-Analytics.md) § "Session Activity Model", applied as
  the events are recorded: turn 1 opens at recorder start; a
  `SessionAwaitingInput` parks the turn; a `SessionResumed` by the Manager or the
  system un-parks it (the session never went idle); a `SessionResumed` by a person
  (or an unknown deliverer) after a park closes the turn at the park and opens the
  next one. The last turn ends at session end (at its park, if parked). A prevented
  halt counted during a turn adds an `ah.anti_halting.recovery_confirmed` event with
  `ah.prevented_halts.leaf` and `ah.recovery.source`.
- **`ah.command_exec`**: one of the agent's commands — a command-string shell the
  agent starts, as the Anti-Halting Monitor defines a command and the shim
  snapshot trigger selects it (`specs/AHR-Event-Fusion.md` § "How the shim
  identifies top-level executions"); a launch wrapper later found to launch the
  agent is dropped without a span — from its command-trace `CommandStart` to its
  `CommandEnd`, a child of the turn it started in (`ah_recorder::CommandExecution`).
  Attributes: `process.executable.name` / `.path`, `process.pid`,
  `process.parent_pid`, `process.working_directory`, `process.exit_code`,
  `ah.command.signal`, `ah.command.execution_id`, `ah.command.env_keys` (environment
  variable **names** only, when the source reports an environment — a remote
  `SpawnRequest` does, the local shim's `CommandStart` event does not),
  `process.command_args` (content: exported only with `include_command_args`) and the
  snapshot attributes below. A non-zero exit or a signal sets an error status.
  On a REST launch the passthrough recorder spans the agent's own commands, as
  the Anti-Halting Monitor places them. A REST session's command spans are
  not yet shown to carry snapshot ids. An `in_place` session takes no
  snapshots. No test checks a copy-on-write REST session's command spans
  (`issues/2026-11-14-no-test-shows-a-rest-sessions-command-spans-carry-snapshot-ids.org`).

Snapshot association happens in the event fusion buffer
(`EventFusionBuffer::attach_telemetry`), which sees every snapshot the recorder
registers (and in `RecordingSession` for a snapshot registered without one): a
command's `ah.snapshot.pre_id` is the session's latest snapshot when it started, and
its `ah.snapshot.post_id` the first snapshot registered after it ended, at which point
its span is emitted. A command that gets no post snapshot within the fusion
correlation timeout (snapshot-less launches), or is still pending when its turn
closes, is emitted without one. A snapshot the recorder numbers is named by its
`RecSnapshot` id in decimal. A snapshot the snapshot service takes (`ah agent fs
snapshot`, the hook-driven path) reaches the recorder over its IPC socket as
`ipc::Request::SnapshotTaken` — label, the provider's snapshot id
(`SnapshotRef::id`) and its reclaimable bytes — and is recorded as a pending
snapshot (id 0, which names nothing), so it is associated under the provider's
snapshot id instead (`RecorderTelemetry::snapshot_taken`); a pending snapshot that
names no provider id (a legacy `Request::Snapshot`) is not associated.
`ah.snapshot.reclaimable_bytes` is set only when the snapshot's producer reported its
exclusive bytes: the snapshot service reports `SnapshotUsage::used_bytes` of a
snapshot that captures content and nothing otherwise (never a false `0`).
`SnapshotTaken` is appended after every earlier IPC request variant, so an older
sender's `Snapshot` still parses; a sender facing a recorder that cannot decode it
falls back to the legacy `Snapshot`. The headless passthrough recorder declines snapshot-service
notifications (its snapshots arrive on its own snapshot-moment channel, which carries
no usage), so its command spans never carry `ah.snapshot.reclaimable_bytes`
(tracked by [2026-11-16-a-rest-launched-sessions-command-spans-never-carry-reclaimable-snapshot-bytes.org](../issues/2026-11-16-a-rest-launched-sessions-command-spans-never-carry-reclaimable-snapshot-bytes.org)).

How the common attributes are sourced on recorder spans (each omitted when unknown,
never invented): `ah.session_id` from `--session-id`, `ah.agent.harness` from
`--agent-software`, `ah.snapshot_provider` from the `--fs-snapshots` selector when it
names a provider (`disable` is `none`, `auto` names none); `ah.org_id`, `ah.team_id`,
`ah.campaign_id`, `ah.milestone_id` (only inside a milestone campaign), `ah.role`,
`ah.parent_session_id` and `ah.sandbox_type` come from the launcher that hands the
recorder its exporter (`RecordArgs::otel`, `RecorderOtelSetup`), which knows the
session record; the recorder cannot observe them.

The recorder's telemetry shield (`recorder_telemetry_shield`) runs the shared
credential detectors (`ah_credentials::secret_patterns::find_assigned_secret_spans`:
signatures, high-entropy tokens, and secret-naming assignments such as `password=…`),
its own match for environment-variable assignments on a command line (an upper-case
name ending in `_TOKEN`, `_SECRET`, `_PASSWORD`, `_API_KEY` and the like, such as
`GITHUB_TOKEN=…`; a number, `true` / `false` or a `$` expansion is not a secret) and
the URL credential stripper; the recorder holds no session secret values. The
environment-variable match stays out of the shared detector, which also masks
conversation history, captured traffic and agent activity, where a qualified key
(`next_token=`, `max_token:`) is ordinary text. Building and emitting spans
takes one short mutex and never waits on the exporter, so neither the PTY loop nor
the recorder IPC does. Without an exporter no span is built and no command is
tracked; only the turn model runs, for the hand-off to the proxy. Both recorders feed
the bridge the same way: the foreground recorder (`ah_tui::record::execute`) and the
headless passthrough recorder (`execute_with_passthrough_api`, which records every
REST-launched session) build it from `AH_TRACEPARENT` and `RecordArgs::otel`, show it
every event they record, the agent's commands from the command trace (on the
passthrough path, the trace of the command-trace bridge the live Anti-Halting
Monitor brings; without the monitor that path traces no commands) and every snapshot
they register, deliver its turns on their notification connection, and finish it
when the recording ends, on every exit path.

### OpenTelemetry Metrics

`crates/ah-analytics` and `crates/llm-api-proxy` export the following OTel metrics
over OTLP (and optional Prometheus `/metrics` scrape on the daemon/server):

| Metric Name                        | Instrument  | Unit         | Attributes                                                                                                                                                                                                                |
| ---------------------------------- | ----------- | ------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `gen_ai.client.token.usage`        | `Histogram` | `{token}`    | `gen_ai.system`, `gen_ai.request.model`, `gen_ai.token.type` (`input`, `output`, `cache_read`, `cache_write_5m`, `cache_write_1h`, `cache_write_default`), `ah.role`, `ah.campaign_id`                                    |
| `gen_ai.client.operation.duration` | `Histogram` | `s`          | `gen_ai.system`, `gen_ai.request.model`, `ah.wait_phase` (`model`, `proxy_credential`, `proxy_rate_limit`)                                                                                                                |
| `ah.llm.cost.usd`                  | `Counter`   | `USD`        | `gen_ai.system`, `gen_ai.request.model`, `ah.role`, `ah.campaign_id`, `ah.team_id`                                                                                                                                        |
| `ah.prevented_halts.count`         | `Counter`   | `{recovery}` | `ah.prevented_halts.leaf` (the leaf key), `ah.recovery.source` (`proxy_credential_rotation`, `proxy_rate_limit_absorb`, `proxy_overload_resume`, `anti_halting_resume`, `dispatcher_restart`, `manager_reply`), `ah.role` |
| `ah.spend.budget.utilization`      | `Gauge`     | `1` (ratio)  | `ah.spend.scope`, `ah.spend.window`, `ah.spend.unit`                                                                                                                                                                      |
| `ah.session.cpu.utilization`       | `Gauge`     | `1`          | `ah.session_id`, `ah.role`, `ah.sandbox_type`                                                                                                                                                                             |
| `ah.session.io.bytes`              | `Counter`   | `By`         | `ah.session_id`, `ah.io.direction` (`read`, `write`)                                                                                                                                                                      |
| `ah.otel.exporter.dropped_items`   | `Counter`   | `{item}`     | `ah.otel.signal` (`spans`, `metrics`), `ah.otel.reason` (`queue_full`, `timeout`, `upstream_error`, `rejected`)                                                                                                           |

How the metrics are derived (`crates/ah-analytics/src/otel.rs`,
`SessionMetricsBridge`, behind the crate's optional `otel` feature — which the
recorder enables, so readers of the analytics store such as the commercial platform
do not take the exporter stack — and fed by the recorder with every event it
records):

- Points are cumulative from the exporter's start; a counter is a monotonic OTLP
  `Sum`, a gauge an OTLP `Gauge`, a histogram an explicit-bucket OTLP `Histogram`.
- Every exporter is one cumulative writer and its resource names it uniquely:
  `service.instance.id` is the daemon's device id for the daemon, and for a
  recorder the session id and its execution epoch, so two recorders of one role,
  model and campaign, on one host or not, never publish the same series, and a
  restart is a new writer whose points start again from its own start time. A
  fleet total is the sum over writers; no session attribute is added to the
  metrics' own dimensions for this.
- `ah.prevented_halts.count` counts the episodes `PreventedHaltsDerivation` counts —
  each dedup key of the [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md)
  Counted-Events table once, through the same `first_sighting` rule the Analytics
  store uses — in the leaf the store counts it in: `ah.prevented_halts.leaf` is the
  leaf key of [Prevented-Halts-Metric.md](Prevented-Halts-Metric.md) § "Leaf
  counters and their names" (`proxy.rate_limit`, `stall.deadlock`, …), the same key
  the store's `PreventedHalt` counter is keyed by. `ah.recovery.source` stays beside
  it as the leaf's coarse source, so a dashboard grouping by source keeps working:
  `proxy.rotation_limit` and `proxy.rotation_auth` → `proxy_credential_rotation`
  (points exported before Prevented-Halts-Metric.md PHM-AREQ3 carry the retired
  leaf `proxy.rotation`); `proxy.rate_limit` and
  `proxy.overload` → `proxy_rate_limit_absorb`; `proxy.overload_resume` →
  `proxy_overload_resume`; `loop.dispatcher_restart` → `dispatcher_restart`;
  `manager.answer` and `manager.continue` → `manager_reply`; every `stall.*` leaf
  and `safety.prompt` → `anti_halting_resume`
  (`recovery_source` in `crates/ah-analytics/src/prevented_halts.rs`). `ah.role` is
  added when known.
  The same count is the session span's `ah.anti_halting.recoveries`.
- `gen_ai.client.token.usage` records each `LlmRequest`'s tokens per type from the
  dialect-independent split the token derivation stores
  (`ah_analytics::processor::llm_request_tokens`): `input` is the uncached input, so
  the input types partition the request's input; `input` and `output` are recorded
  whenever usage was reported, cache types only when non-zero. Buckets are the GenAI
  conventions' recommended boundaries. `gen_ai.system` comes from the captured
  provider host (shared mapping, `ah_otel::semconv`), omitted when unknown.
- `ah.llm.cost.usd` prices the same tokens with the built-in price table on the
  request's date; an unpriced model adds nothing (never a false `0.0`).
- `ah.spend.budget.utilization` is observed by the server at every metric export,
  one point per row of `GET /api/v1/spend/status`
  ([Spend-Circuit-Breakers.md](Spend-Circuit-Breakers.md)): the row's `usedPercent`
  / 100, committed spend over the row's `limit`, reservations excluded.
  `ah.spend.scope`, `ah.spend.window` and `ah.spend.unit` are the row's `scope`,
  `window` and `unit`; a cap of 0 has no point. A series that stops arriving means
  the producer stopped, never that spend is low.
- `ah.session.cpu.utilization` is the CPU time over the wall-clock time of one
  sampling window (two cumulative `ah_analytics::ResourceSample`s; `1.0` is one core
  busy throughout) and `ah.session.io.bytes` adds the window's bytes read and written,
  each under its `ah.io.direction` (`read` and `write`, never summed). The windows
  come from the recorder's session resource sampler (below).
- Metric attributes are scrubbed like span strings (content attributes removed,
  secrets and URL credentials replaced) by `TelemetryEmitter::record_metric`; the
  emitter's common span attributes are not added to metrics.

#### The session resource sampler (`crates/ah-recorder/src/resource_sampler.rs`)

The recorder samples its session's CPU and I/O; it is the only producer of
`ah.session.cpu.utilization` and `ah.session.io.bytes` (operator decision,
2026-11-12, relayed by fm-mgr).

- **Who and when.** Both recorders — `ah agent record` in the foreground (`execute`)
  and the headless passthrough recorder (`execute_with_passthrough_api`), including
  the direct launchers' in-process recorder — start one `ResourceSampler` once the
  recorded process is spawned, **only while the session exports telemetry** (its
  span bridge has an exporter, `RecorderTelemetry::exports`). With export off, or
  `[telemetry.otel]` absent, no sampler thread starts and no `/proc` entry is read
  for it. A remote command-exec passthrough recording (no local recorded process)
  samples nothing.
- **What.** The recorded process (on the foreground path the command supervisor,
  whose tree is the agent's) and every process below it, walked breadth-first down
  the kernel's per-thread `/proc/<pid>/task/<tid>/children` lists, or, on a kernel
  without them (`CONFIG_PROC_CHILDREN` unset), from one scan of `/proc` per sample.
  Per process: cumulative CPU time `utime + stime + cutime + cstime` of
  `/proc/<pid>/stat` (the `c` fields are the children it waited for), file bytes
  `read_bytes` and `write_bytes` of `/proc/<pid>/io`
  (`ah_hang_diag::progress::linux::IoSampler`). A sample is the sum over the tree,
  plus the session's tmpfs writes (next item), added to the write direction;
  consecutive samples form a window, handed to
  `RecorderTelemetry::observe_resource_window`.
- **tmpfs writes: the growth of the tmpfs files the session holds open for
  writing.** `write_bytes` never charges writes to tmpfs or ramfs files, so the
  write direction adds a second quantity, defined per **file**, not per process or
  descriptor. It is the definition of the session's tmpfs write bytes, not an
  approximation of some other count:
  - **Held.** A tmpfs or ramfs regular file is _held_ at a tick when the tick's scan
    finds a listed process of the tree holding it on a descriptor open for writing
    (`O_WRONLY` or `O_RDWR`; a descriptor open only for reading does not hold it).
    The scan is `ah_hang_diag::progress::linux::TmpfsFileScan`: a descriptor's file
    system is found from its `fdinfo` `mnt_id` and the process's `mountinfo`, and
    only a descriptor already known to be on tmpfs or ramfs is `stat`ed, through
    `/proc/<pid>/fd/N`, which also reaches a file renamed or deleted while open. A
    file is identified by its device and inode.
  - **Content extent.** On tmpfs, the file's size capped by the memory the file
    system has allocated to it (`st_blocks` × 512, whole pages); on ramfs, which
    keeps no allocation, its size.
  - **The quantity.** The session's tmpfs write bytes are the sum, over files and
    over each pair of consecutive ticks at which a file is held, of the rise of its
    content extent between the two ticks (nothing when it fell), **whoever made the
    content**: a process of the tree or one outside it. A file held by several
    processes or descriptors — a parent and the child writing through a descriptor
    it inherited, `script > log` at every level of a tree, a descriptor passed over
    a socket — is one file and counts once, at the largest extent its descriptors
    showed that tick. A session-wide table keeps each held file's extent as last
    seen.
  - **What raises the extent.** Content tmpfs holds for the file: `write(2)` and
    its variants, stores through a shared mapping, `fallocate(2)`, and a read
    through a shared mapping of a page never written, which makes tmpfs allocate
    that page to the file. A write into a hole counts the whole page it allocates,
    as `write_bytes` charges a whole dirtied page; growth by several appenders adds
    up. On tmpfs, an extension that allocates nothing (`ftruncate`, a seek past the
    end) adds nothing until its pages are allocated; on ramfs it is growth of the
    size and counts.
  - **What does not.** Reads through a descriptor, seeks and position moves;
    rewriting content inside the extent; a fall (a truncation, a hole punched),
    after which the file is measured from the lower extent, so a rewrite counts
    again; content made while no tick finds the file held: before the first tick
    that finds it (its extent then is the baseline, whether at the session's first
    sample or later), between a tick that last finds it and its next sighting (a
    file no listed process holds for writing leaves the table, its counted bytes
    kept), and in a file opened, written and closed between two ticks.
  - **Bounds.** One tick examines at most 16 384 descriptors over all the listed
    processes, begins none after 250 ms, and holds each process to 4096 descriptors
    and 50 ms. A process or descriptor past the budget is not read that tick, so a
    file seen only through it is not held that tick. The table holds only the files
    held at the last tick, so it never exceeds 16 384 entries.
  - **No overlap with `/proc`.** tmpfs and ramfs writes are never in `write_bytes`,
    and every other file system's are only there, so no byte is in both.
- **Interval and bounds.** One sample per second, on fixed ticks, on a thread of the
  sampler's own — never the PTY or event loop, so it cannot delay the agent, the
  recorder's output or its shutdown. A sample lists and reads at most 256 processes
  (the same breadth-first prefix each time; the cut is counted as a truncated
  sample, and tracked processes not reached keep their last counts while they
  exist); the `/proc` scan
  examines at most 65 536 entries. A sample that runs past the next tick skips the
  ticks it overran instead of queueing them.
- **A consistent snapshot.** A reaped child's CPU time and `/proc` bytes move into its
  parent's counters (`wait(2)`), so a sample that reads the parent after a reap and
  the child before it would count the child twice. One sample therefore (1) lists
  the tree; (2) checks every tracked process the listing lacks, before any counter is
  read: one whose pid is gone or belongs to a later process was reaped, and the
  kernel moves a reaped process's use into its parent before it releases the pid, so
  that use is in whatever counters step 3 reads; (3) reads every listed process's
  counters (a fresh `stat` for the listing's start time, then `io`); (4) verifies
  that every listed process still exists with the same start time (a zombie exists;
  a process being reaped, state `X`, does not) and re-checks the unlisted ones step 2
  found still there. The kernel marks a child `X` before it adds the child's use to
  the parent's counters, so when every listed process passes step 4, no reading
  includes another's use. A sample in which a listed process vanished or was
  replaced, a read failed, or a tracked process died during steps 3–4 is **torn**.
  It is discarded: the totals do not move, no window is emitted, and the next tick
  tries again. After 4 torn samples in a row, the next sample is taken even if it is
  torn, and so is the last sample at session end. A torn sample that is taken leaves
  out every listed process that vanished, and keeps the last counts of one whose
  read failed but which still exists. So there is a window at least every 5 ticks
  while the recorded process runs. tmpfs bytes are read after step 4, outside the
  snapshot, on every tick, whether the sample is taken or discarded. A file's
  content extent is a property of the file, not of any process: a reap moves CPU
  time and `/proc` bytes into the reaper's counters but never a file's size or
  allocation, so no reap, and no order of reads around one, can make an extent count
  twice. Within a tick every sighting of a file collapses to one entry, and across
  ticks each file's rise is measured against its own last extent. Reading them
  inside the snapshot would widen the window in which a reap tears it from
  microseconds to up to 50 ms a process.
- **A process that leaves the tree.** Between two samples:
  - A process that is reaped is counted no further itself; its use, including what
    it did after the last sample that saw it, is in its reaper's counters. When the
    reaper is a member of the tree, the session's sum stays level across the reap.
  - A process still running outside the tree (orphaned and re-parented to `init` or
    a subreaper above the recorded process), or a zombie there, keeps the counts it
    was last seen with and is not sampled again. Its later work is not counted.
  - tmpfs bytes once counted always stay. A file that only that process held leaves
    the tmpfs table, and its later growth is not counted.
  - A process that starts and exits between two samples is seen only through its
    reaper's counters.

  A process's counted value never falls while it exists. Its `/proc` counters only
  grow, and a read that falls (a zombie's `io` is unreadable and reads as zero)
  keeps the last counts. The exported totals advance by the rise of the sum over a
  mark. After a **clean** sample (consistent, the listing complete, every tracked
  process accounted for), the mark becomes that sum. A drop, such as a process
  reaped outside the tree whose use left the session, then holds the totals still
  for that window, and later growth counts again. After any other sample that is
  taken (torn, or with the listing cut at the cap), the mark stays at the highest
  sum since the last clean sample. There, a drop may come back: a process reaped
  after its reaper was read, or by a process the capped listing did not reach. Such
  a drop is repaid before the totals move again. **Guarantee:** the exported
  totals never decrease, and they never count any use twice. Their CPU time and
  `/proc` bytes never exceed the use of the tree's current members (which includes
  their reaped descendants) plus the last observed use of the processes that left
  the tree alive; their tmpfs bytes are the quantity the tmpfs item above defines,
  each file's growth counted once. The CPU time and `/proc` bytes may fall short of
  the use: through use lost to automatic reaping (a process reaped outside the
  tree, or by a reaper that does not wait, such as one that ignores `SIGCHLD`,
  whose use reaches no member's counters), the later work of a process that left
  the tree alive, and a process beyond the 256-process cap.

- **Session end.** When the recorded process has exited (the passthrough recorder's
  run returns; the foreground recorder reaches its session-end teardown) and on
  every other exit path (the sampler is dropped before the span bridge ends), the
  sampler takes its last sample, emits its last window and stops, waiting at most
  2 s for a sample in progress, before the session span ends and the exporter is
  flushed. A sample that finds the recorded process gone measures nothing and emits
  no window.
- **Platforms.** Linux only. On macOS and Windows the recorder starts no sampler and
  a session exports neither metric: nothing, never a zero for a quantity that was
  not measured (tracked by [2026-11-16-the-session-resource-sampler-runs-only-on-linux.org](../issues/2026-11-16-the-session-resource-sampler-runs-only-on-linux.org)).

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

Configuration lives under `[telemetry.otel]` in a **trusted layer**: the
user's own configuration file, the system file, or the organization's or
team's database configuration (an enrolled workspace file counts too). Which
layers decide the table for the daemon, for the sessions it launches and for
an inherited table is in "Exporter Lifecycle" and
[Configuration.md](Configuration.md) § "`[telemetry]` Section". A repository's
`.agents/config.toml` does not choose where its sessions export or what
credentials travel with them (see "Trusted-layer export settings" below).

The example is a user's `config.toml` (or a system file, or an org database
fragment):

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
# never written inline (enforced by the config loader), and honoured only from
# a trusted layer: a repository's credential references are ignored.
public_key_env = "LANGFUSE_PUBLIC_KEY"
secret_key_env = "LANGFUSE_SECRET_KEY"
# Also accepted: public_key_file / secret_key_file / api_key_env / api_key_file,
# and headers_env = { "<header>" = "<ENV_VAR>" } (any preset; never replaces a
# preset header). Not credentials, so written inline:
# tenant_id = "123456"     # grafana: X-Scope-OrgID / Grafana Cloud instance id
# dataset = "agent-harbor" # honeycomb: x-honeycomb-dataset

# Service and environment tags attached to OTel Resource.
service_name = "agent-harbor"
environment = "production"

# Content export controls (all default to false; always gated by Outbound Secret
# Shielding). A repository may turn one off, never on.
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

### Trusted-layer export settings

The export settings of `[telemetry.otel]` are honoured only from trusted
layers (milestone M6; approved 2026-11-12 by the operator, relayed by fm-mgr):
the system and user files, the organization, team, workspace and repository
**database** layers, a workspace file at its enrolled revision, and the
invoking user's own `AH_*` variables, `--config` and flags. A repository's
in-tree `.agents/config.toml` and `.agents/config.user.toml`, and an unenrolled
workspace file, are untrusted. The rule is the one `breakage-reports.endpoint`
follows, and the keys are security-critical keys of
[Configuration.md](Configuration.md) § "Security-critical keys and the
monotonic policy floor":

- **Ignored from an untrusted layer**: `endpoint`, `preset` and `protocol`
  (the preset chooses the default endpoint and which environment variables are
  read as credentials), every credential reference (`public_key_env`,
  `public_key_file`, `secret_key_env`, `secret_key_file`, `api_key_env`,
  `api_key_file`, and each `headers_env` entry), and `tenant_id` and `dataset`
  (which route the data within a collector). The highest trusted layer's value
  stands; with none, the key is unset.
- **Narrow only**: `include_prompts`, `include_tool_arguments`,
  `include_command_args` and `include_command_output` widen what leaves the
  machine, so a repository may turn one off but not on; `hash_account_names`
  narrows it, so a repository may turn it on but not off.
- **The repository's to set**: `enabled` (a repository may switch export on or
  off), `service_name`, `environment` and the queue and timing keys. A
  repository's `enabled = true` exports only to an endpoint a trusted layer
  configured: with no trusted `endpoint` and no trusted preset that has a
  canonical one, export stays off. An organization that must also keep a
  repository from switching export on pins `telemetry.otel.enabled`.

The configuration loader applies the rule at the end of every resolution
(`config_core::otel_floor`), so every reader of the table gets it: `ah` at
startup, the daemon's host layers, the REST executor's per-session resolution
and the campaign span's table, and `ah_cli::telemetry::pinned_inherited_table`
(which reads the floored table). An ignored value is never an error and never
stops a session: the loader warns once per process on standard error, naming
the key and the layer and never the value, and the executor logs the ignored
keys per session. `ah config --explain-security` reports each key's requested
and effective value, and each `headers_env` entry as its own row
(`telemetry.otel.headers_env.<header>`). A repository cannot pin these keys
either.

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
agent's traffic. The table reaches the proxies by environment inheritance from
the process that resolved it (see "Exporter Lifecycle"). A proxy inside a local
sandbox gets the table with its session's relay and sends its spans through the
session listener instead of to the table's endpoint (see "Exporter Lifecycle",
"Telemetry from inside a sandbox").

approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

### Exporter Lifecycle

Every process that exports runs its own `ExportPipeline` and flushes it, bounded,
when it ends. No process forwards another's spans, with one exception: a process
inside a session's local sandbox exports through the daemon's session listener,
and the daemon forwards what it receives to the session's collector (below,
"Telemetry from inside a sandbox"). That is the only channel between exporting
processes.

approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

- **Which table a process uses** (`ah_otel::launch::effective_table`): an inherited
  `AH_TELEMETRY_OTEL` wins; otherwise the process's own layered configuration.
  The launcher is authoritative because it resolved layers its children may not
  see (the daemon's organization and team database layers). An inherited table
  is still bound by the `enforced` pins of the process's own **trusted** layers
  (tier `configured`: the system and user files, the database layers, an
  enrolled workspace file; [Configuration.md](Configuration.md) § "Non-overridable
  pins (generalized)"): at startup `ah` re-applies each such pin on
  `[telemetry.otel]`, on a table containing it or on a key inside it — the pinned
  value, or none for a key pinned at its default — and re-exports the result
  (`ah_cli::telemetry::pinned_inherited_table`), so an `AH_TELEMETRY_OTEL` set in
  a user's shell cannot override an organization's pinned endpoint or content
  switches. Untrusted (repository) and invoking-user pins are not re-applied: a
  repository's pin must not rewrite a launcher's endpoint. `ah` resolves
  `[telemetry.otel]` from its layered configuration (system, user, workspace file,
  repository `.agents/config.toml`, repo-user, DB workspace layer, `AH_*`, CLI;
  the export settings from its trusted layers only, "Trusted-layer export
  settings") at startup and, unless it inherited a table, exports it — also a disabled one, so a
  child does not fall back to a table of its own — as `AH_TELEMETRY_OTEL`, with
  `AH_TELEMETRY_STATUS_DIR`, into its own environment
  (`ah_cli::telemetry::export_launch_env`). Every process it launches inherits
  both: the proxy entry points, `ah agent record`, a nested `ah`. A table that
  fails validation is logged and never exported. `[telemetry]` is a section of the
  configuration schema root (`config_core::schema::SchemaRoot`), so a file that
  sets it still loads.
- **Daemon** (`ah server start`, `ah daemon serve`, the access point): the daemon
  serves every repository on the host, so neither the repository whose `ah`
  auto-spawned it nor the environment it inherited chooses its table. At startup
  it discards the inherited `AH_TELEMETRY_OTEL` and `AH_TELEMETRY_SESSION`
  (`ah_otel::LAUNCHER_SCOPED_VARIABLES`) and exports the `[telemetry.otel]` table
  of the host's own layers — system, user, environment; never the workspace or
  repository of its working directory — (`ah_cli::telemetry::export_daemon_launch_env`),
  the rule `daemon.idle-timeout-secs` already follows
  ([Auto-Daemonization.md](Auto-Daemonization.md) § "Activity and idle shutdown").
  It installs its exporter from that table
  (`ah_cli::telemetry::DaemonTelemetry`, status component `ah-server`) and flushes
  it in the `otel-flush` shutdown phase, bounded at 2 s (the shutdown watchdog of
  [Auto-Daemonization.md](Auto-Daemonization.md)). Its resource also carries
  `service.instance.id`, the host's device id (`ah_device_id`, one per host and OS
  user, stable across restarts), so a Prometheus backend receiving OTLP keeps two
  machines' daemons apart as two `instance`s; the daemon's own producers record
  through its host emitter (`DaemonTelemetry::emitter`: the recorder's shield, no
  content), the VCS activity metrics consumer under a series budget of its own
  ([VCS-Activity-Metrics.md](VCS-Activity-Metrics.md) § "Cardinality") (amended in
  VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr). The daemon's only span is the
  `ah.campaign` span its REST executor emits (below, "The campaign span"), and it
  does not go through this exporter.
  Its REST executor (`TaskExecutor::session_telemetry_env`) adds to every session
  launch and relaunch, beside `AH_TRACEPARENT`:
  - `AH_TELEMETRY_SESSION` (`ah_otel::LaunchSessionAttributes`, JSON): the
    session's organization, team (its configuration scope), campaign (the root of
    the spawn DAG, which is also the campaign key of the trace), parent session,
    role (the `sdk.role` / `role` task label) and sandbox type (the host's local
    sandbox — `linux-sandbox`, `macos-seatbelt`, `windows-sandbox` — unless the
    session's task asked for none, `sandbox.profile = "disabled"`, which is
    `unrestricted`). No milestone: the executor does
    not know one;
  - `AH_TELEMETRY_OTEL`, when the session's own configuration — its organization's
    and team's database layers over the file layers of its workspace
    (`resolve_session_config`), their `enforced` pins applied and the export
    settings taken from trusted layers only — sets a table.

  A session never inherits the daemon's own `AH_TELEMETRY_OTEL` or
  `AH_TELEMETRY_SESSION`: both are removed from every launch and relaunch
  before the session's variables are applied. Otherwise one repository's
  configuration would choose where another repository's sessions export and
  what content they carry. A session whose configuration sets no table exports
  nothing. A session configuration that cannot be resolved, or whose table
  fails validation, is logged and the session is handed a disabled table (fail
  closed: its processes do not fall back to a resolution of their own, which
  lacks the database layers and their pins).

- **The campaign span** (`ah.campaign`, `crates/ah-rest-server/src/campaign_telemetry.rs`):
  the REST executor emits it for every campaign it runs — the spawn DAG of one
  root session (a session with no parent), the Manager and every sub-session
  created through `spawnSession` / `POST /api/v1/tasks/{id}/sub-sessions`. Its
  context is the campaign context every session of the DAG derives
  (`SessionTraceIds::derive(root, …).campaign`, the parent each recorder's
  `ah.session` names) and it has no parent. It is emitted once, when the root
  session ends — the executor observes its process exit, or stops or cancels it — and covers
  the root's lifetime, from its creation (`created_at`) to its end (`ended_at`).
  A sub-session that outlives the root still belongs to the trace (OpenTelemetry
  lets a child end after its parent). Attributes: `ah.campaign_id`, `ah.task_id`, `ah.session_id` of the
  root, `ah.org_id`, `ah.team_id` when the root runs under a team, and an error
  status when the root failed; no `ah.milestone_id` (the executor knows none). It
  is exported with the **root session's own** `[telemetry.otel]` table — the table
  its recorder and proxies use (`resolve_session_config`, the session's
  organization and team database layers over its workspace files) — never the
  daemon's host table, for the reason sessions never inherit the daemon's: one
  repository's campaign must not reach a collector another repository, or the
  host, configured. A root whose configuration sets no table, a disabled table or
  one that fails validation emits no campaign span. The executor keeps one
  exporter per distinct table (status component `ah-server`), started on first
  use, scrubs the span with the recorder's telemetry shield (the executor holds no
  session secret values) and flushes it, bounded at 5 s, in the background. A
  campaign whose root was running when the daemon stopped is not emitted by the
  next daemon (the executor that observes the root's end emits it). The loop
  driver emits no campaign span: it neither propagates a trace context to the
  sessions it launches nor runs an exporter
  (tracked by [2026-11-16-the-loop-driver-emits-no-campaign-span-and-tags-only-its-implementation-sessions.org](../issues/2026-11-16-the-loop-driver-emits-no-campaign-span-and-tags-only-its-implementation-sessions.org)).
  Ownership: M4 left the campaign span to M5's campaign trace, and the operator
  confirmed on 2026-11-12 that M5 owns it (implemented there).
- **Recorder**: `ah agent record` (foreground and headless passthrough) and the
  direct launchers' in-process recorder set `RecordArgs::otel`
  (`ah_cli::telemetry::recorder_otel_setup`): an exporter of their own (component
  `ah-recorder`), the recorder's telemetry shield, the table's content policy and
  the attributes of `AH_TELEMETRY_SESSION`; the recorder fills in what it knows
  itself. While it exports, the recorder also runs the session resource sampler
  (§ "OpenTelemetry Metrics", "The session resource sampler"), stopped with its last
  window before the session span ends. The exporter is flushed (5 s) when the
  recording ends. The loop driver
  hands its campaign id, its current milestone and the role `implementer` to the
  implementation sessions it launches the same way; its coordinator, reviewer and
  supervisor launches carry no attributes yet
  (tracked by [2026-11-16-the-loop-driver-emits-no-campaign-span-and-tags-only-its-implementation-sessions.org](../issues/2026-11-16-the-loop-driver-emits-no-campaign-span-and-tags-only-its-implementation-sessions.org)). A foreground `ah <agent>` run started
  from a shell has no launcher attributes, so its recorder exports only what it
  knows itself (tracked by [2026-11-16-a-direct-ah-agent-run-exports-no-launcher-attributes.org](../issues/2026-11-16-a-direct-ah-agent-run-exports-no-launcher-attributes.org)).
- **Proxies**: install from `AH_TELEMETRY_OTEL` as above (component
  `llm-api-proxy`). A proxy inside a local sandbox exports through the relay
  (next item).

  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

- **Telemetry from inside a sandbox** (`ah_otel::relay`,
  `crates/ah-rest-server/src/handlers/telemetry_ingest.rs`). The
  request-capture wrapper of a sandboxed session runs inside the sandbox
  ([LLM-Request-Capture.md](LLM-Request-Capture.md) § "LLM spans from inside the
  sandbox"), and the configured collector is not one of the session's necessary
  services: its port is never opened to the sandbox, on the host's loopback or
  elsewhere ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
  §7, "Necessary services"). Telemetry from inside leaves only through the daemon's
  token-only session listener, authenticated as the session, and the daemon exports
  it:
  - _Delivery._ For a launch whose sandbox reaches the session listener,
    `ah agent start` sets `AH_TELEMETRY_RELAY` to the listener's ingest base,
    `<listener>/api/v1/telemetry/otel/ingest` as the sandbox reaches it, and
    carries the session's `AH_TELEMETRY_OTEL`, `AH_TRACEPARENT` and
    `AH_TRACESTATE` across the sandbox's environment allowlist with it. None
    holds a secret, and the vendor credentials still stop outside. A launch whose
    sandbox reaches no session listener carries none of them: nothing inside
    can reach a collector, so nothing inside exports.
  - _The exporting side._ A process whose environment names a relay installs its
    exporter from its table as usual. Only the transport changes: OTLP/HTTP with
    binary protobuf bodies to `<relay>/v1/traces` and `<relay>/v1/metrics`, with
    the single header `authorization: AhSessionToken <AH_SESSION_TOKEN>`. The
    table's endpoint, protocol and credential references are not used. A relay
    without a session token is refused like a table naming an unset variable
    (`SettingsError::MissingEnv`), so the process exports nothing rather than
    export unauthenticated. Service name, environment, vendor preset (and so its
    attribute aliases), content policy, shield and queue tuning are the table's
    and the process's as before.
  - _Authentication._ The ingest takes the session's capability token and nothing
    else, as the session's ledger routes do. A call without it, or with an SDK
    token, which names no single session, is refused `401` on the session listener
    and on the main port. An ended session's token is still accepted, so a
    wrapper's last flush as its session ends is not lost. Served by a single-user
    daemon only.
  - _The forwarding side._ The body is decoded as the OTLP message of its signal
    (another media type is `415`, a body that does not decode `400`, a body over
    16 MiB `413`) and exported to the token's session's **own** collector: the
    session's `[telemetry.otel]` table resolved as for the campaign span (its
    organization and team database layers over its workspace files, export
    settings from trusted layers only), through an exporter the daemon keeps per
    distinct table (status component `ah-server`). It is never exported with the
    daemon's host table or to a destination the request names. On the way the
    daemon:
    - re-applies the session table's content policy, which removes every content
      attribute and event the table does not request, and every content attribute
      of a metric point whatever the policy;
    - runs the recorder's telemetry shield over every string, including the
      resource's and each instrumentation scope's name, version and attributes,
      and removes every attribute holding bytes, which the shield cannot scan;
    - stamps every span `ah.session_id` = the token's session, replacing any value
      the sender set, and so does an event's copy of it (a preset's alias).
      The sender cannot name a session anywhere else: `ah.session_id` is removed
      from the resource, from links and from metric points. Metric points get no
      session attribute, which would multiply every series by the sessions
      reporting it;
    - sets the resource's `service.name` and `deployment.environment.name` to the
      table's.

    Everything else is kept as the sender exported it: the rest of the resource,
    the scopes, and every span's trace and span ids, parent id, `tracestate`,
    flags, times, kind, status, events and links. A relayed span therefore sits
    in the session's trace exactly where it would have been exported directly.
    The forwarded telemetry waits in a second bounded queue of the pipeline
    (`max_queue_size` items, the oldest request dropped first, counted as
    `queue_full`) and never makes the request wait on the collector.

  - _Answers._ `200` with the OTLP response message once queued; `200` with a
    partial success rejecting every item when the session's configuration
    exports nothing (disabled, unset or refused), so the exporter does not
    retry; `503` when the configuration cannot be resolved or the exporter
    cannot start ([OTLP/HTTP response](https://opentelemetry.io/docs/specs/otlp/#otlphttp-response)).
  - _When the listener is unreachable_ (the daemon stopped, the session
    listener's port refused): the exporter treats it as an unreachable
    collector. The batch is dropped and counted (`upstream_error` or
    `timeout`), the exporter backs off, and the agent's traffic never waits on
    it. Nothing is buffered on disk.
  - _What the session can do with it._ The session's agent shares the
    wrapper's environment, so it can export through the relay too, as can an
    `ah` it starts. Everything it sends is attributed to its own session, scrubbed
    and filtered as above, and reaches only the collector its own configuration
    names. It gains no route to the collector and no vendor credential. The
    daemon does not check a span's trace id against the session's: a span the
    agent invents can claim any trace, but it carries the agent's session id.

  Why OTLP/HTTP itself: it is the protocol the pipeline already speaks, so a
  sandboxed exporter changes only its endpoint and one header, and the daemon
  decodes the official `opentelemetry-proto` messages, keeping the sender's
  resource and trace context without a translation of its own. Binary protobuf
  only, because no exporter of Agent Harbor's sends OTLP/JSON. Rejected: the
  notification sink the wrapper already connects to (the recorder would need an
  exporter for another process's spans and a framing of its own, and a
  session's sink takes one connection); and opening the collector as a further
  necessary service (the operator's decision of 2026-12-04: a collector, local
  or remote, is never reachable from the sandbox).

  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

- With no table, or `enabled = false`, no process starts an exporter.
- **Vendor credentials stop at the exporters** (milestone M8). The variables
  that can hold a vendor credential are the presets' defaults
  (`LANGFUSE_PUBLIC_KEY`, `LANGFUSE_SECRET_KEY`, `DD_API_KEY`,
  `HONEYCOMB_API_KEY`, whatever the preset) and every variable the effective
  table names (`public_key_env`, `secret_key_env`, `api_key_env` and the values
  of `headers_env`): `ah_otel::vendor::credential_env_names`. The processes that
  export inherit them as before: the daemon, `ah agent record`, the session's
  `ah agent start` and the `llm-api-proxy` entry points. The agent exports
  nothing, and each place `ah` starts it removes them, after the launching
  process's exporter has read them:
  - `ah agent start` takes them out of its own environment where it removes
    its other internal variables (`agent::start::scrub_internal_env_vars`), and
    hands them explicitly to the exporting processes it still starts, the
    request-capture wrapper and the remote relay; its Linux sandbox arm, which
    builds the agent's environment from an allowlist, removes them from that
    environment last, so a command entry cannot add one back;
  - `llm-api-proxy raw-tls-mitm-launch` and `remote-relay-launch` remove them
    from the agent they start (`llm_api_proxy::otel::withhold_telemetry_credentials_from_the_agent`);
  - the recorder removes them from the command it records, unless that command
    is itself one of the exporting processes above (`ah` or `llm-api-proxy`),
    which removes them from the agent in turn.

  **A nested `ah` exports nothing directly.** An `ah` the agent starts inherits
  the table, as before, but none of the credentials: under a preset that needs
  one, its exporter does not start and its status names the missing variable
  (`SettingsError::MissingEnv`), so nothing it does is exported under the
  operator's keys. A preset that needs none (a local collector) is unaffected. The agent is code the
  server does not trust, and an `ah` it starts is under its control: whatever
  that `ah` could read, the agent could read too. The work a nested `ah`
  launches through the daemon is a session of its own, which the daemon launches
  with that session's table and exports as usual.

  Rejected: a relay that hands the credentials to a nested `ah` out of band
  (a socket or an inherited descriptor, as the launch's secrets reach a
  server-launched `ah`). Any such channel is open to the agent, which starts the
  nested `ah` and can impersonate it, so it would give the agent the keys again
  with one more step.

### Configuration Validation (fail-closed)

`ah_config_types::telemetry::OtelConfig::validate` refuses the table — whether or not
`enabled` is set, because a committed secret is in the repository either way — when:

- a credential is written inline: `api_key`, `secret_key`, `public_key`, `headers`,
  `token`, `password`, `authorization`, or any other key ending in `_key`, `_token`,
  `_secret` or `_password`. The error names the key and its reference form
  (`<key>_env` / `<key>_file`, or `headers_env`);
- `endpoint` carries URL user-info (`https://user:secret@host`), is not an `http` /
  `https` URL, or is missing for an enabled `custom` preset;
- the `langfuse` preset is given `protocol = "otlp-grpc"` (Langfuse ingests OTLP
  over HTTP only), or `tenant_id` / `dataset` is empty or not printable ASCII (each
  is sent as a header value);
- any other key is unknown (a misspelled `*_env` must not silently disable
  authentication), an `*_env` value is not an environment variable name, a
  `headers_env` key is not an HTTP header name, or a batch setting is out of range
  (`max_queue_size >= 1`, `1 <= max_export_batch_size <= max_queue_size`, positive
  delays).

A credential the preset needs that is missing when the exporter starts is an error
naming the variable that should hold it — the configured `*_env`, else the preset's
default variable — and a referenced secret file that cannot be read or is empty is
an error naming the key and the path (`ah_otel::vendor::resolve_preset`). The
exporter is then not installed; `ah telemetry status` reports the error.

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
A transport success (2xx, gRPC `OK`) whose response carries an OTLP
`partial_success` with `rejected_spans` (`rejected_data_points` for metrics) above
zero is accepted only in part: the rejected count is dropped and counted
(`ah.otel.reason = "rejected"`), the collector's `error_message` is logged and kept
as the status file's last error, and only the rest count as exported.
`ah.otel.exporter.dropped_items` is exported as a cumulative, monotonic OTLP `Sum`
whenever it changed. The worker also wakes at least once a second to refresh the
process's status file (see "CLI Diagnostic Surface"); the hot path never touches it.

Metrics take the same worker and transport. A measurement is folded into its series
under a short mutex; at most `max_queue_size` series (instrument plus attribute set)
are kept, and a measurement that would open another is dropped and counted
(`ah.otel.signal = "metrics"`, `queue_full`). Each cycle exports every series that
changed since its last accepted export, in requests of at most
`max_export_batch_size` points. A refused or timed-out request counts its points as
dropped (`upstream_error` / `timeout`) and leaves its series marked changed, so the
next accepted export carries their cumulative values: a failure loses an export,
not a total. An instrument name is bound to its first declaration; a measurement
under the same name with another kind or unit is rejected. A measurement recorded
inside a trace (`TelemetryEmitter::record_metric_in`; the recorder passes its
current turn) leaves that trace's `trace_id` and `span_id` as the OTLP `Exemplar`
of its series' point (the latest per series) when the preset asks for exemplars
(`grafana`).

A producer with many series of its own records them under a **named series
budget** (`TelemetryEmitter::with_series_budget`, `ExportPipeline::set_series_budget`):
its series count against that budget's limit only and never against
`max_queue_size`, so neither the producer nor the process's other metrics can crowd
out the other (a measurement past a budget is dropped and counted as `queue_full`,
like one past the shared limit). A gauge series its producer no longer reports is
**retired** (`TelemetryEmitter::retire_metric`): it is exported once more with its
last value and removed once that export is accepted, and while it waits it counts
against no limit (amended in VAM-M2, approved 2026-11-29 by operator, relayed by fm-mgr; the VCS
activity metrics consumer is the one user,
[VCS-Activity-Metrics.md](VCS-Activity-Metrics.md) § "Series").

### Preset Behavior Matrix

| Preset          | Default Protocol & Endpoint                                                                            | Auth Header Wiring                                                                                | Vendor-Specific Attribute Mappings                                                                                                                                                                                                           |
| --------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`langfuse`**  | `otlp-http` `https://cloud.langfuse.com/api/public/otel` (or `LANGFUSE_HOST` + `/api/public/otel`)     | `Authorization: Basic base64(<public_key>:<secret_key>)` from `public_key_env` / `secret_key_env` | Maps `ah.campaign_id` -> `langfuse.session.id`, `ah.role` & `ah.milestone_id` -> `langfuse.trace.tags`, `ah.cost.usd` -> `langfuse.cost.total`, and formats `gen_ai.content.prompt` / `completion` events for Langfuse Generation rendering. |
| **`datadog`**   | `otlp-http` `http://127.0.0.1:4318` (local DD Agent) or `https://otlp.datadoghq.com` (`DD_SITE` aware) | `dd-api-key` from `api_key_env` (`DD_API_KEY`) when direct intake is used                         | Sets `dd.llmobs.ml_app` from `service_name`, maps `ah.campaign_id` -> `dd.session_id`, `ah.role` -> `dd.llmobs.agent_role`, and populates `gen_ai.*` span attributes for Datadog LLM Observability trace explorer.                           |
| **`grafana`**   | `otlp-grpc` `http://127.0.0.1:4317` or Grafana Cloud OTLP gateway                                      | `Authorization: Basic ...` or `X-Scope-OrgID` (from `tenant_id` / `GRAFANA_INSTANCE_ID`)          | Attaches `trace_id` exemplars to `gen_ai.client.token.usage`, `ah.llm.cost.usd`, and `ah.prevented_halts.count` metric histograms/counters so Grafana Prometheus panels jump straight to Tempo traces.                                       |
| **`honeycomb`** | `otlp-http` `https://api.honeycomb.io`                                                                 | `x-honeycomb-team` (from `api_key_env` / `HONEYCOMB_API_KEY`) and optional `x-honeycomb-dataset`  | Flattens high-cardinality bubble-up dimensions (`ah.campaign_id`, `ah.milestone_id`, `ah.session_id`, `ah.cost.miss_reason`, `ah.active_proxy.rule_id`, `ah.snapshot_provider`) for BubbleUp anomaly detection.                              |
| **`custom`**    | User-specified `endpoint` and `protocol` (`otlp-grpc` or `otlp-http`)                                  | Custom `headers_env` map                                                                          | Pure OpenTelemetry `gen_ai.*` and `ah.*` semantic conventions with zero vendor aliases.                                                                                                                                                      |

How the presets resolve (`ah_otel::vendor`; the emitter adds the aliases to a span
before the scrubber runs, so every alias is shielded like the attribute it copies,
and never overwrites an attribute the span set):

- **`langfuse`**: the public and secret keys are required (`LANGFUSE_PUBLIC_KEY` /
  `LANGFUSE_SECRET_KEY` by default); the endpoint is `endpoint`, else
  `$LANGFUSE_HOST/api/public/otel` (validated like `endpoint`), else Langfuse Cloud.
  `langfuse.trace.tags` is a string array; the Generation's input and output are
  copied from the prompt and completion events into `langfuse.observation.input` /
  `langfuse.observation.output`, which are content (`include_prompts`) like the
  events.
- **`datadog`**: the intake is direct — `https://otlp.<DD_SITE>` (`datadoghq.com`
  by default) unless `endpoint` is set — when `api_key_env` / `api_key_file` is
  configured; an explicit endpoint that is not loopback is direct intake too. Direct
  intake requires the key (`DD_API_KEY` by default) and sends it as `dd-api-key`;
  the local Agent gets no key.
- **`grafana`**: the tenant is `tenant_id`, else `GRAFANA_INSTANCE_ID`. With an API
  key configured (`api_key_env` / `api_key_file`; no default variable) the request
  carries `Authorization: Basic base64(<tenant>:<key>)` (Grafana Cloud; the tenant is
  then required); otherwise `X-Scope-OrgID: <tenant>` when a tenant is known.
- **`honeycomb`**: the key is required (`HONEYCOMB_API_KEY` by default) and sent as
  `x-honeycomb-team`; `dataset` as `x-honeycomb-dataset`. Each bubble-up dimension
  the span carries is made a top-level string attribute and copied onto each of the
  span's events, which Honeycomb stores as rows of their own.

### CLI Diagnostic Surface

- `ah telemetry status [--json]`: Shows active OTel preset, resolved endpoint, queue
  depth, exported span/metric counts, dropped-item count, and secret-shield redaction
  count.
- `ah telemetry test-export`: Sends a synthetic self-test trace (`ah.campaign` ->
  `ah.session` -> `gen_ai.chat` with a canary secret in its prompt attribute) through
  the full Outbound Secret Shielding + OTLP exporter pipeline, verifying both upstream
  connectivity (`200 OK`) and that the canary secret was replaced with its
  `[REDACTED]` placeholder before serialization.

How `ah telemetry status` reaches the exporters of other processes: every
exporter's worker writes a status file, `<dir>/<component>-<pid>-<n>.json`
(`ah_otel::status`), atomically, when it starts, at least once a second, after each
export cycle and, marked `stopped`, when it shuts down. It holds the component,
pid, preset, protocol, endpoint (which carries no user-info), queue depth and
capacity, exported spans and metric points, `ah.otel.exporter.dropped_items` per
signal and reason, and redactions — never a header. The directory is
`AH_TELEMETRY_STATUS_DIR`, else `$XDG_STATE_HOME/agent-harbor/telemetry`
(`~/.local/state/…`) or `%LOCALAPPDATA%\agent-harbor\telemetry`, created
owner-only. A file not refreshed within its own `stale_after_ms` (three export
timeouts plus 11 s) belongs to a process that died: it is shown `stale` and left
out of the totals; a file older than 24 h is removed by the reader. Status files
were chosen over a query to the daemon because the proxies and recorders are not
daemon clients and must not become ones for telemetry, and a file costs the hot
path nothing. `ah telemetry status --json` prints `ah_otel::status::StatusDocument`:
the `configured` exporter of this process (preset, protocol, resolved endpoint,
source `inherited` / `configuration`, and the error that stops it, such as a missing
credential variable), `processes` (each status file plus `active` / `stale`), and
`totals` over the active ones.

`ah telemetry test-export` starts a dedicated exporter (component `ah-cli`) for the
effective table, forced enabled; generates a fresh canary in GitHub-token form
(`ghp_` and exactly 36 alphanumerics, so the shared GitHub-token signature of the
pattern backstop matches every canary, not only those whose random part clears
the entropy floor);
shields the trace with a scanner that knows the canary as a session secret
(replacement `[REDACTED]`); exports the prompt event for this trace only, so the
replacement is visible at the collector; records the token and cost metrics inside
the LLM span; flushes; and succeeds when the shield replaced the canary and the
collector accepted all three spans: every export of the self-test's own pipeline
was a transport success with no spans rejected in its `partial_success`, and
nothing was dropped. A partial rejection fails the self-test with the collector's
message. The self-test is
`ah_otel::self_test::test_export`, which the REST route below runs too.

### REST and WebUI Diagnostic Surface

The daemon serves the same two diagnostics over REST, for the WebUI's telemetry
health view (`crates/ah-rest-server/src/handlers/telemetry_otel.rs`; wire shapes in
`crates/ah-rest-api-contract/src/telemetry_otel.rs`, camelCase; the route reference
is [REST-Service/API.md](REST-Service/API.md) § "OpenTelemetry Export Health"):

- `GET /api/v1/telemetry/otel/status` → the `ah telemetry status --json` document
  (`ah_otel::status::status_document`) for the daemon: `configured` (its own
  table, which the daemon exported from the host's layers at startup as
  `AH_TELEMETRY_OTEL`, reported with source `configuration`), `processes` (every
  status file in the daemon's status directory, each `active`, `stale` or
  `stopped`) and `totals` over the active ones.
- `POST /api/v1/telemetry/otel/test-export` (optional body `{ "timeoutSecs" }`,
  1–60, default 15) → the self-test against the daemon's own table, with a
  dedicated exporter reporting as `ah-server-test-export`; `200` with `ok`,
  `accepted`, `canaryReplaced`, the exported, expected and dropped counts, the
  canary's redaction count, the synthetic trace id and, when `ok` is false, which
  check failed. `409` when no table is configured or a self-test is already
  running (one at a time per daemon: each run starts an exporter and sends traffic
  to the collector); `422` when the table cannot export (a validation error or a
  missing credential variable, named, never its value).
- **Authorization.** Both routes describe and drive the host's exporters: the
  status lists every exporter process on the host whatever repository or
  organization its session belongs to, and the self-test sends traffic to the
  host's collector with the host's credentials. They are gated like the
  admin-gated configuration reload's host-scoped `servers` subsystem: an
  administrator (owner, admin, platform administrator, or a role that may manage
  executors) on a single-tenant server — whose local owner is one — and only a
  platform administrator on a multi-tenant server. A refusal is `403` and is
  audit-logged; neither route is in the task-scoped SDK token's allowlist.
- **What is returned.** Counters, presets, protocols and endpoints, which
  validation guarantees carry no user-info. Never a header, a credential value or
  the canary: the status files hold none, and the self-test reports only how many
  times the canary was replaced.

The WebUI's telemetry health view (Settings) polls the status route while it is
visible and shows the configured exporter (preset, protocol, endpoint, source, and
the error that stops it), every exporter's queue depth, exported span and metric
point counts and redactions, an alert for any dropped items (by signal and reason)
and for stale exporters, the totals, and a button that runs the self-test and
shows its verdict.
