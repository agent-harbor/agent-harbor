<!-- cspell:ignore promtool -->

# Remote LLM Proxy: Usage Metrics

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: what the proxy counts of the usage the
> providers report on the wire, as Prometheus series on its `/metrics`.
>
> **Status:** 🚧 Proposed. Specs only; nothing here is implemented until the operator approves this PR. The
> requirements are `[status:proposed]`. The consumer is the infra repository's fleet observability
> (`metacraft-pm` `infrastructure/fleet-observability.md` OBS-AREQ16 and § 4.8, landed 2026-11-21, milestone
> OBS-M12), which scrapes these series and draws the dashboard; it needs no change to scraping, because the
> fleet's probe already copies every `ah_llm_proxy_` line.

## Overview

The remote LLM proxy (`llm-api-proxy serve-remote`) carries the fleet's agents to Anthropic, OpenAI, Google
and other providers, and sees every response. It already reads the usage object of each one for the
cold-cache ledger ([Loss-Metrics.md](Loss-Metrics.md) LOSS-AREQ3), and it exports account health, limit
windows and losses. It exports **no token count and no dollar figure**, so the operator's question
(2026-11-21: "aggregate tokens per second, reported API rate costs, etc.") cannot be answered from
Prometheus.

The operator's rulings on the first drafts:

- Track the raw numbers the providers report, counted by the proxy so that every device is covered with no
  per-device setup.
- "We can normalize the provider-specific terms to something that we define as a metric name."
- Cost: "both, separate series": the token counters, and a separate **list-price** dollar counter. The dollars are
  the session viewer's API-equivalent figure (`ah_llm_cost::session_cost::request_cost`): the public list price
  of the tokens, or the provider's own dollars where it sends them. They are never the subscription "real"
  or plan-worth figure.

This spec defines the series, their labels, where in the code they are produced, and the tests. It changes
no routing, selection or admission behavior: these are observations.

**Related:** [Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics) (the family prefix, the admin
surface), [Loss-Metrics.md](Loss-Metrics.md) (LD-8 asked for "the proxy's own per-model token counters"; these
are them), [LLM-Request-Capture.md](LLM-Request-Capture.md) (what can be trusted in a response's usage),
[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md) (the device-side export, a
separate path, see [Relation to the OpenTelemetry export](#rum-otel)).

<a id="rum-state"></a>

## What exists (read on `agents` at `c67ef0a6`, 2026-11-21)

- `/metrics` of `serve-remote` renders in `remote/observability.rs` (`render_metrics`,
  `render_cold_cache_loss`). It has no usage family. The `proxy` entry point has the unlabelled
  `prompt_tokens_total` and `completion_tokens_total` of its status document; they stay as they are and are
  not these series.
- The usage object is read by `ah_llm_cost::normalize_usage` (`crates/ah-llm-cost/src/usage.rs`) into the
  as-reported `TokenUsage`, and `UsageBreakdown::from_usage` reconciles the dialects into disjoint
  categories. `live_usage::stream_usage` merges a stream's `message_start` and `message_delta`.
  `account_cache.rs` already calls both for the cold-cache ledger.
- The remote path sees each exchange at `remote/injection.rs` (`self.accounts.cold_cache.record(exchange)`),
  where the exchange carries the credential (so the account), the path (so the dialect), the status and the
  response body.
- Live on the fleet's Prometheus, 2026-11-21: 31 `ah_llm_proxy_*` names, about 21 accounts (16 Claude, 3 Codex,
  2 agy) and about 3.4 successful requests per second; none of the series is a token count or a cost.

<a id="rum-decisions"></a>

## Decisions

| ID    | Decision                                                                                                                                                                                                 |
| ----- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| RUM-1 | The proxy counts usage; no per-device exporter is needed for these series (operator, 2026-11-21).                                                                                                        |
| RUM-2 | Provider terms are normalized to the token types of [RUM-AREQ1](#rum-areq1) (operator, 2026-11-21).                                                                                                      |
| RUM-3 | Tokens and list-price dollars are separate families; no series carries both (operator, "both, separate series").                                                                                         |
| RUM-4 | The dollars are the API-equivalent figure of `request_cost`, never the subscription real cost (`RealCostBasis`, `plan_real_cost`).                                                                       |
| RUM-5 | A request that cannot be priced is counted apart, never as 0.                                                                                                                                            |
| RUM-6 | A provider cost field (`usage.cost`) is used verbatim where sent (`reported_cost_usd`); none of Anthropic, OpenAI or Gemini sends one, and whether a provider in use does is open ([RUM-Q1](#rum-open)). |

<a id="rum-areqs"></a>

## Requirements

<a id="rum-areq1"></a>

### RUM-AREQ1: Tokens are counted by type, with one meaning for every provider `[status:proposed]`

- _Outcome_: For every exchange whose response carries a usage object, the proxy adds the reported token
  counts to `ah_llm_proxy_usage_tokens_total{agent,provider,account,model,type}`, a counter. `type` is one of
  `input`, `cache_read`, `cache_write_5m`, `cache_write_1h`, `cache_write`, `output`, the categories of
  `ah_llm_cost::UsageBreakdown`, which are disjoint: `input + cache_read + cache_write_5m + cache_write_1h +
cache_write` is the request's whole input and `output` is all of its output. `input` is input that was
  neither read from nor written to a cache, whatever the provider's own convention. The mapping is the table
  below. A count the response does not carry adds nothing; an absent field is never exported as 0.
- _Measure_: for one recorded exchange per dialect ([RUM-T-1](#rum-tests)) the counters equal the table's
  values; Anthropic with cache fields present and OpenAI with `cached_tokens` present give the same `input`
  for the same underlying request.
- _Rationale_: the providers disagree on whether "input" includes cache hits (Anthropic excludes them, OpenAI and
  Gemini include them), so a naive sum over providers is wrong; the operator wants one vocabulary.
- _Observation_: `rate(ah_llm_proxy_usage_tokens_total[5m])` by `type`, `account`, `model` or `provider`.

| `type`           | Anthropic Messages                                                                                                                          | OpenAI Chat                                                                          | OpenAI Responses / Codex                                                           | Gemini / agy                                                   |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------- | -------------------------------------------------------------- |
| `input`          | `input_tokens` (already excludes cache)                                                                                                     | `prompt_tokens` less `prompt_tokens_details.cached_tokens` and `.cache_write_tokens` | `input_tokens` less `input_tokens_details.cached_tokens` and `.cache_write_tokens` | `promptTokenCount` less `cachedContentTokenCount`              |
| `cache_read`     | `cache_read_input_tokens`                                                                                                                   | `prompt_tokens_details.cached_tokens`                                                | `input_tokens_details.cached_tokens`                                               | `cachedContentTokenCount`                                      |
| `cache_write_5m` | `cache_creation.ephemeral_5m_input_tokens`; a `cache_creation_input_tokens` total with no tier split lands here, the API's default lifetime | none                                                                                 | none                                                                               | none                                                           |
| `cache_write_1h` | `cache_creation.ephemeral_1h_input_tokens`                                                                                                  | none                                                                                 | none                                                                               | none                                                           |
| `cache_write`    | none                                                                                                                                        | `prompt_tokens_details.cache_write_tokens`                                           | `input_tokens_details.cache_write_tokens`                                          | none                                                           |
| `output`         | `output_tokens`                                                                                                                             | `completion_tokens` (reasoning included)                                             | `output_tokens` (reasoning included)                                               | `candidatesTokenCount` plus thoughts, as `UsageBreakdown` does |

Whether `input` includes the cache fields in a response is inferred from which cache fields it carries
(`input_semantics` in `usage.rs`); a response with no cache fields is unambiguous. Reasoning tokens are a
subset of `output`, so they are not a `type`: `ah_llm_proxy_usage_reasoning_tokens_total{agent,provider,account,model}`
counts them where the provider reports them (`completion_tokens_details.reasoning_tokens`,
`output_tokens_details.reasoning_tokens`), and is never added to `output`. Audio and tool-use-prompt counts are
outside `UsageBreakdown` and outside this spec.

`provider` is `anthropic`, `openai`, `gemini`, `xai` or `other`, from the upstream the exchange went to.

<a id="rum-areq2"></a>

### RUM-AREQ2: How much of the traffic the figures cover is a series `[status:proposed]`

- _Outcome_: `ah_llm_proxy_usage_exchanges_total{agent,provider,account,model,usage}` counts upstream responses
  the proxy relayed, with `usage` = `reported` (the response carried a usage object), `estimated` (a stream
  cut before its final usage event: the counts it carried are added to the token counters, but a count the
  proxy estimated from streamed text, LRC-AREQ1, is **not**; only wire-reported numbers are counted), or
  `absent` (a non-2xx answer, or a body with no usage object). A stream is cut when the provider breaks it off
  or when the agent cancels it (closes the connection, resets its HTTP/2 stream, or closes a WebSocket during a
  turn): the provider billed what it generated, so a cancelled stream is one exchange like any other, and the
  proxy stops reading the provider's stream once the agent is gone. A Responses turn reports its usage only in
  its terminal event, so a turn cancelled before it counts `absent`. One upstream response is one exchange; a request
  retried on another account is two exchanges, each under its own account, because each consumed upstream usage.
  The account is the one the attempt was sent on, even when the answer to it switched the session to another.
  Only inference requests are exchanges, as for the usage record (LRC-AREQ1): a `count_tokens` call is none,
  replayed or not. An answer the proxy makes itself in place of an upstream fault (a switch's local answer) is
  not an upstream response and is not counted; the fault it replaced is. A Gemini answer whose last chunk has no
  candidate with a `finishReason` was cut, and is `estimated` like a cut Anthropic stream. An answer the proxy
  absorbs and retries without the agent seeing it (an overload answer, or a stream that failed before any output)
  is an upstream response too, counted under the account it was sent on.
- _Measure_: [RUM-T-2](#rum-tests): a cut stream counts `estimated` and adds no estimated output; a 429 counts
  `absent`. A stream the agent cancels over HTTP/1.1 or HTTP/2, or the provider cuts, is one `estimated`
  exchange and one served request; a WebSocket turn the agent closes is one exchange
  (`tests/remote_cancelled_streams.rs`).
- _Rationale_: a total shown without its coverage is a guess; the dashboard shows the share beside every
  total.
- _Note_: `absent` includes every non-2xx answer, so a burst of rate-limit answers lowers the share exactly as a
  provider's wire-format change does; the state split (`usage`) is what tells them apart, and a consumer shows it
  beside the share.
- _Observation_: the ratio of `usage="reported"` to all exchanges; an alert candidate is a flat `reported` counter
  while `requests_total` rises (a provider changed its wire format).

<a id="rum-areq3"></a>

### RUM-AREQ3: Dollars at list price are a separate counter, and the unpriced are counted apart `[status:proposed]`

- _Outcome_: `ah_llm_proxy_usage_list_price_cost_usd_total{agent,provider,account,model,source}` counts, in USD,
  each priced exchange's API-equivalent cost, computed by the code `session_cost::request_cost` uses, so the
  proxy and the session viewer cannot differ (the proxy calls the same function, factored to take the
  model, `TokenUsage` and day if it takes a `UsageRecord` today). `source` is `provider_reported` when
  `reported_cost_usd` finds the provider's own `usage.cost` (used verbatim), else `price_table`:
  `PriceTable::cost_with(model, UsageBreakdown, PricingModifiers::from_usage, day)` with
  `PriceTable::builtin_shared()` and the UTC date of the response. It is added per exchange when the
  exchange completes, so a later price-table change moves only later exchanges.
  `ah_llm_proxy_usage_unpriced_exchanges_total{agent,provider,account,model}` counts an exchange with usage that
  `request_cost` cannot price (a model the table does not have); it adds nothing to the dollar counter. The
  proxy never calls `RealCostBasis` or `plan_real_cost`, and no series is a subscription or plan-worth figure.
  No series carries both a token count and a dollar figure.
- _Measure_: [RUM-T-3](#rum-tests): for one exchange per dialect the counter equals
  `request_cost(...).api_equivalent`; an unknown model raises `unpriced` and not the dollar counter; an exchange
  with a provider `usage.cost` is counted with `source="provider_reported"` at that value.
- _Rationale_: the operator wants the raw token numbers and, separately, a list-price figure that matches what
  the session viewer shows as API-equivalent; mixing them in one series would make the dollars look like a
  measurement.
- _Observation_: `increase(...[1h])` and `[1d]` by `account` and `model`; the dashboard titles the dollars
  "list-price equivalent" and shows the unpriced count beside them.

<a id="rum-areq4"></a>

### RUM-AREQ4: Rate-limit headroom the provider reports is a gauge per account `[status:proposed]`

- _Outcome_: For a provider that reports limits in response headers on an API-key account
  (`anthropic-ratelimit-{requests,tokens,input-tokens,output-tokens}-{limit,remaining,reset}`,
  `x-ratelimit-{limit,remaining,reset}-{requests,tokens}`), the proxy exports
  `ah_llm_proxy_account_ratelimit_limit{agent,account,resource}`, `..._ratelimit_remaining{...}` and
  `..._ratelimit_reset_timestamp_seconds{...}`, gauges, `resource` in `requests`, `tokens`, `input_tokens`,
  `output_tokens`. A reset in the header's own format (an RFC 3339 time, or a duration) is exported as a Unix
  timestamp. Subscription accounts keep `account_window_utilization_ratio` and
  `account_window_reset_timestamp_seconds` ([Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics)); these
  gauges are added only for accounts whose provider sends the headers above, and none of the fleet's accounts is
  such an account today, so the family may be empty at first. Each resource's three gauges come from the latest
  response that carried any of its headers: a field that response lacks is not exported, never taken from an
  older one.
- _Measure_: [RUM-T-4](#rum-tests): a recorded response with the headers sets the three gauges to their
  values; a subscription response sets none of them.
- _Observation_: `remaining / limit` per account and resource.

<a id="rum-areq5"></a>

### RUM-AREQ5: The labels are bounded `[status:proposed]`

- _Outcome_: `account` is the raw account name, written with the same label value the existing
  `ah_llm_proxy_account_*` families use, so the usage series join to them on `account`. (`hash_account_names` is only
  the OTel `[telemetry.otel]` switch, one span attribute; `serve-remote` has no metrics hash setting, and this spec
  adds none.) `model` is the model id the request names (the one the price lookup uses) from a closed allow-list: every model id of the builtin price
  table, each allowed only on accounts of its own provider's section (`anthropic`, `openai`, `google`), with
  `other` for every other string and for an id served on an account of another provider, because a client
  chooses its model string (the price lookup uses the real id; only the label is bucketed). `agent` and
  `provider` are closed sets. No session, request, device, campaign or token is a label (LOSS-INV3 and the rule
  of [Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics)). With the table of 2026-11-23 (18 Anthropic,
  26 OpenAI and 9 Gemini ids) and the fleet's 16 Claude, 3 Codex and 2 agy accounts, a family keyed by account
  and model is at most 16 × 19 + 3 × 27 + 2 × 10 = 405 series, and the token family at most 1,904 (each dialect
  carries only its own types: 5, 4 and 3); allowing every id on every account would let the token family reach
  21 × 54 × 6 = 6,804. The proxy keeps the counters in memory and they restart at 0 with the proxy, which
  `rate` and `increase` handle.
  Prometheus's `rate` and `increase` do not see the first increment of a series, so a counter that moves rarely
  can lose all of what it counted: `usage_unpriced_exchanges_total`, and the `source="provider_reported"` series of
  the dollar counter, are therefore exported at `0`, from the first scrape, for every account the proxy serves and
  every allow-listed model of the provider its agent is served by (about 405 series each). An account first seen
  in an exchange (its agent speaks to several providers, it was added since the last scrape, or it is served
  through another provider's host) gets the series of every other model of that exchange's provider at `0` with
  it; the first increment of its first pair is then not seen by `increase()`, as for any new series. The token and exchange counters are not pre-created: one lost exchange per new label set
  is negligible against their volume.
- _Measure_: [RUM-T-5](#rum-tests): a request naming a thousand different model strings adds one series (`other`),
  and an OpenAI model id served on a Claude account is `other`;
  the `account` value of every usage series equals the one the `ah_llm_proxy_account_*` series carry for the same
  account.
- _Rationale_: an unbounded label would make the proxy's `/metrics`, and the Prometheus that stores it, grow
  with whatever a client sends.

<a id="rum-invs"></a>

## Invariants

- **RUM-INV1.** Counting never changes or delays an exchange: a failure to read a usage object counts the
  exchange `absent` and nothing else. The counters are updated after the response is relayed.
- **RUM-INV2.** A counter never decreases except by a proxy restart. A price-table change never rewrites a counter
  (RUM-AREQ3).
- **RUM-INV3.** A token counter holds only wire-reported numbers; the dollar counter holds only list-price or
  provider-reported dollars; neither is derived from the other in the proxy's output.
- **RUM-INV4.** No credential, token, prompt text or response text reaches a label or a value.
- **RUM-INV5.** A rate-limit reading (RUM-AREQ4) holds only until its own reset: once
  `..._ratelimit_reset_timestamp_seconds` is in the past, the provider's window has restarted and a consumer
  treats that resource's `limit` and `remaining` as unknown, not as the current headroom, until a newer response
  sets them again.

<a id="rum-unpriced-log"></a>

## Design: unpriced models in the log

This design serves [RUM-AREQ3](#rum-areq3) (an exchange that cannot be priced is counted apart) while
keeping [RUM-AREQ5](#rum-areq5) (the labels stay bounded). The unpriced counter's `model` label is `other`
for every name the table lacks, so it says that traffic is unpriced but not which model. When the table
lacks a newly released model, a large share of the traffic can go unpriced with nothing naming the model;
one log line per new name tells the table's maintainer which row is missing without making a label
unbounded.

The first time an exchange of a given model name is counted in `usage_unpriced_exchanges_total`, the proxy
logs one WARN event `llm_proxy_model_unpriced` with two fields: `model`, the name the request gave, and
`provider`, the closed `provider` label of [RUM-AREQ1](#rum-areq1). Later unpriced exchanges of that name log
nothing. Because a client chooses the string, the name is bounded before it is kept or logged: every
character outside printable ASCII becomes `?`, and only its first 128 characters are kept (a longer name ends
in `...`); names equal after that are one name. At most 32 names are logged per process; the exchange that
would log a 33rd logs `llm_proxy_unpriced_models_capped` (WARN, field `logged` = 32) once instead, and no
unpriced name is logged after it until the proxy restarts. The event carries nothing else of the request: no
account, session, device, request id, prompt or response. The `model` label stays the closed set of
RUM-AREQ5 (`other` for a name the table lacks); only the log names the model. The event is logged after the
counters' lock is released.

[RUM-T-9](#rum-tests) checks it: an exchange of a model no table has raises the unpriced counter and logs
exactly one `llm_proxy_model_unpriced` naming it; a second exchange of the same name raises the counter again
and logs nothing; an exchange of a priced model logs nothing; a name with control characters and thousands of
characters is logged bounded; 40 distinct names log 32 events and one `capped` event.

An alert on the unpriced share (more than 2% of a provider's exchanges with usage unpriced over an hour)
points to the log for the name.

<a id="rum-code"></a>

## Where it is produced

- A `UsageLedger` is fed at the remote path's hook in `remote/injection.rs`, next to
  `self.accounts.cold_cache.record(exchange)`, with the same exchange. It reads `normalize_usage` and
  `UsageBreakdown::from_usage` (as `account_cache.rs` does), `reported_cost_usd`, and the response headers the
  admin-surface limit readers already see (`account_limits.rs`, `credential_broker.rs`).
- `render_usage` in `remote/observability.rs`, called from `render_metrics` beside `render_cold_cache_loss`, writes
  the families with their `# HELP` and `# TYPE` lines even with no sample.
- `proxy` and `raw-tls-mitm*` read the same fields (`mitm.rs`, `metrics/mod.rs`) but serve one session on its
  own host, not the fleet's traffic; whether any entry point other than `serve-remote` carries fleet traffic is
  to be confirmed by the owner ([RUM-Q2](#rum-open)), and the family is added there only if it does.
- [Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics) lists the new families when this is implemented.

<a id="rum-otel"></a>

## Relation to the OpenTelemetry export

[OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md) defines `gen_ai.client.token.usage` and
`ah.llm.cost.usd`, produced by each session's recorder on its device and exported only from hosts configured to
export. It is partial by construction, carries `ah.campaign_id` and `ah.team_id`, has no account attribute, and
prices with the table; it is a different path for a different consumer. This spec does not change it, and the
fleet's dashboard does not depend on it.

<a id="rum-tests"></a>

## Tests

Each is seen failing against a deliberate break, then passing.

| ID      | Test                                                                                                                                                                                                                                                                                                                                                    |
| ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| RUM-T-1 | One recorded exchange per dialect (Anthropic with cache read and both write tiers, OpenAI Chat, Responses, Gemini) gives the table's counters; `input` is equal for the same underlying request. Break: map OpenAI `input` to `prompt_tokens`.                                                                                                          |
| RUM-T-2 | A cut stream counts `estimated` and adds no estimated output; a 429 and a body with no usage count `absent`. Break: count the estimate.                                                                                                                                                                                                                 |
| RUM-T-3 | The dollar counter equals `request_cost(...).api_equivalent` for one exchange per dialect; an unknown model raises `unpriced` and not the dollars; `usage.cost` is used verbatim with `source="provider_reported"`. Break: price with a stale table; add 0 for unpriced.                                                                                |
| RUM-T-4 | A response with the API-key limit headers sets the three gauges; a subscription response sets none. Break: drop the reset conversion.                                                                                                                                                                                                                   |
| RUM-T-5 | A thousand model strings add one `other` series; every `account` value equals the one the `ah_llm_proxy_account_*` series carry; no label is a session, request or device id. Break: label by the raw model string.                                                                                                                                     |
| RUM-T-6 | A body that fails to parse does not change the relayed response, and counts `absent` (RUM-INV1). Break: propagate the parse error.                                                                                                                                                                                                                      |
| RUM-T-7 | A real `promtool check metrics` accepts the rendered exposition, including empty families, and every family has its `# TYPE` line. Break: a family without its `# TYPE` line (promtool 3.11 accepts that, so the test checks the line itself).                                                                                                          |
| RUM-T-8 | Right after start, before any exchange, `usage_unpriced_exchanges_total` and the `provider_reported` dollar series exist at 0 for every known account and allow-listed model; one unpriced exchange then reads as an increase of 1. Break: create the series at the first increment.                                                                    |
| RUM-T-9 | An unknown model raises `unpriced` and logs exactly one `llm_proxy_model_unpriced` with its name; a repeat of the name logs none; a priced model (one of the newest rows) logs none and raises the dollars; a hostile name is logged bounded; past 32 names one `capped` event and no more. Break: log every unpriced exchange; drop a new model's row. |

<a id="rum-open"></a>

## Open questions

- **RUM-Q1.** Does a provider the fleet uses send a dollar field in `usage` (OpenRouter's `usage.cost`; xAI's
  `cost_in_usd_ticks`, which `reported_cost_usd` does not read)? Read `captures.ndjson` before adding a reader; the
  `provider_reported` source exists only if one does.
- **RUM-Q2.** Does any entry point other than `serve-remote` carry fleet traffic (see
  [Where it is produced](#rum-code))?
- **RUM-Q3.** `stream_usage` merges an estimated output into the usage it returns; RUM-AREQ2 needs it to say which
  fields were estimated. _Answered (EWS12 S1):_ no change to `stream_usage` is needed. The counts come from
  `response_usage`, which merges only the usage pieces on the wire, and `stream_usage` is read only for its flag
  saying the stream was cut.
