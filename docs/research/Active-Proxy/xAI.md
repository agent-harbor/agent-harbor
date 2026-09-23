---
title: xAI Active-Proxy Evidence
status: Live access probe blocked before inference; public API experiment pending
last_updated: 2026-08-24
---

# xAI Prompt-Cache Behavior Under Response Rewriting

## Evidence metadata

| Field               | Value                                                         |
| ------------------- | ------------------------------------------------------------- |
| Provider            | xAI                                                           |
| Target API surfaces | Chat Completions and Responses API                            |
| Probed surface      | Grok Build CLI subscription authentication bootstrap          |
| Research date       | 2026-08-24                                                    |
| Evidence level      | `docs_only`; live inference `access_blocked`                  |
| Model               | None selected because the request stopped before inference    |
| Third-party client  | Grok Build 1.0.5 alpha                                        |
| Transport           | No inference transport established                            |
| Continuation modes  | Full-history chat and stateful `previous_response_id` pending |
| Authentication      | No Grok login and no `XAI_API_KEY`                            |
| Region              | Unknown                                                       |

The Grok Build subscription backend at `cli-chat-proxy.grok.com`, the public
`api.x.ai` API, and the `grok.com` web application are separate evidence
surfaces. This file does not transfer a result among them.

## Decision summary

xAI's current documentation is unusually explicit about the mechanism relevant
to Active Proxy:

- caching is automatic over the exact prefix at the start of the message list;
- editing an earlier assistant message breaks matching from that edit onward;
- `x-grok-conv-id` for Chat Completions and `prompt_cache_key` for Responses
  provide sticky routing to the same cache server;
- cache entries are per-server, best-effort, and can be evicted;
- cache reads are reported as `cached_tokens` in API usage;
- stateful Responses continuation keeps provider-original history behind
  `previous_response_id` and therefore cannot transparently learn a downstream
  rewrite without reconciliation.

This supports the Active Proxy rollback model but does not answer the central
sibling-retention question. The installed client could not make a live request,
so latest-only versus retained siblings remains unknown for every xAI surface.
Active correction is observe-only.

## Live access probe XA-ACCESS-001

### Method

The credential-safe inventory found Grok Build 1.0.5 alpha and a local
configuration directory, but no active login and no `XAI_API_KEY`. A minimal
single-turn request disabled subagents, limited the run to one turn, requested
JSON output, and used a harmless exact acknowledgement prompt.

### Result

The CLI returned before inference with an explicit not-signed-in error and
offered browser or device-code login. No provider response, usage object, cache
counter, or inference request was available. This is an authentication blocker,
not a measured cache miss.

Starting a device-code login would create new external authentication state and
requires operator participation. It was not initiated implicitly.

## Surface separation

| Surface                 | History model                                      | Cache routing                       | Active Proxy question                                                     |
| ----------------------- | -------------------------------------------------- | ----------------------------------- | ------------------------------------------------------------------------- |
| Chat Completions        | Client resends the complete `messages` array       | `x-grok-conv-id` HTTP header        | Do original and corrected siblings coexist on one sticky cache server?    |
| Responses, full input   | Client supplies typed input/history                | `prompt_cache_key` request field    | Does the same routing key retain multiple exact prefixes?                 |
| Responses, stateful     | Provider history behind `previous_response_id`     | Provider state plus prompt caching  | How can the provider-original response be reconciled with a rewrite?      |
| Responses, WebSocket    | Provider state retained on a long-lived connection | Socket-local state and response IDs | Can a response be corrected before the server commits continuation state? |
| Grok Build subscription | Client behavior not captured                       | Unknown                             | Which API, routing key, and usage fields does the CLI expose?             |

Stateful continuation is not merely a cache optimization. xAI documents that
the server preserves prior inputs, reasoning, and outputs and continues by
response ID. A proxy that only changes downstream bytes would leave this stored
history unchanged.

## Primary documentation evidence

### XA-DOC-001 — Exact automatic prefix caching

[How Prompt Caching Works](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/how-it-works)
documents that the service compares messages from the start of the array and
reuses the longest exact initial sequence found from an earlier request. It also
states that caching is not guaranteed because of routing and memory-pressure
eviction.

This establishes prefix locality but does not document how many sibling entries
one server retains.

### XA-DOC-002 — Editing prior assistant content

[What Breaks Caching](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/multi-turn)
shows an assistant-message edit as a cache miss for the edited suffix and warns
that reasoning models require prior `reasoning_content` or stateful Responses
continuation.

For Active Proxy, the safe expectation is that tokens before the corrected item
remain eligible while all tokens from the item through the old checkpoint must
be rewritten. Whether the newly corrected and original suffix entries coexist
is still an empirical question.

### XA-DOC-003 — Client-selected cache routing

[Maximizing Cache Hits](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/maximizing-cache-hits)
documents:

- `x-grok-conv-id` for Chat Completions;
- `prompt_cache_key` for Responses;
- sticky routing to the same server as the purpose of both values.

[Best Practices and FAQ](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/best-practices)
adds that entries are per-server and can be evicted at any time. Changing the
routing identity is therefore a useful negative control, but the production
proxy should preserve the client's identity when evaluating a rewrite.

### XA-DOC-004 — Cache accounting

[Usage and Pricing](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/usage-and-pricing)
documents:

- Chat Completions: `usage.prompt_tokens_details.cached_tokens`;
- Responses: `usage.input_tokens_details.cached_tokens`;
- positive `cached_tokens` as the cache-hit signal.

xAI does not document a separate cache-write counter on these surfaces. A later
positive read is required to prove a write; latency alone is insufficient.

### XA-DOC-005 — Stateful Responses

[Generate Text](https://docs.x.ai/developers/model-capabilities/text/generate-text)
documents that Responses stores prior inputs, reasoning, and model responses by
default and can append new input with `previous_response_id` without resending
the full conversation. The active-proxy adapter must treat this as
provider-original state, not as a client-visible history that a response rewrite
automatically changes.

## Known cache contract

| Concept               | Field or mechanism                    | Documented behavior                      | Unresolved for Active Proxy                |
| --------------------- | ------------------------------------- | ---------------------------------------- | ------------------------------------------ |
| Cache enablement      | Automatic                             | Exact initial message prefixes cached    | Minimum effective size and write timing    |
| Chat routing          | `x-grok-conv-id`                      | Sticky routing to one cache server       | Sibling retention and capacity             |
| Responses routing     | `prompt_cache_key`                    | Same sticky-routing purpose              | Sibling retention and interaction with IDs |
| Chat read accounting  | `prompt_tokens_details.cached_tokens` | Positive value identifies a hit          | Streaming and Grok Build exposure          |
| Responses accounting  | `input_tokens_details.cached_tokens`  | Positive value identifies a hit          | Stateful versus full-history attribution   |
| Write accounting      | None documented                       | Later reads must establish availability  | Concurrent visibility                      |
| Retention             | Provider managed                      | Eviction can occur at any time           | Typical TTL, refresh, and capacity         |
| Stateful continuation | `previous_response_id`                | Provider stores and appends conversation | Rewrite reconciliation                     |

## Required experiments

### Stateless sibling fork

After an operator provisions a public API key:

1. choose one current Grok model and a prefix safely above any observed cache
   threshold;
2. use one stable `x-grok-conv-id` for Chat Completions;
3. write and confirm a common-prefix hit;
4. write original child A and corrected child B;
5. revisit A → B → A while recording `cached_tokens`;
6. repeat with a different conversation ID as the routing negative control;
7. repeat the same matrix on Responses with one `prompt_cache_key`;
8. preserve encrypted reasoning content for every reasoning-model replay.

A hit for each child after alternation is the decisive result. A miss is not
enough to conclude latest-only unless repeated under stable routing, a confirmed
warm common prefix, and short elapsed time because xAI documents best-effort
eviction.

### Stateful reconciliation

Create one stored Responses chain, rewrite a harmless assistant marker
downstream, and compare:

1. continuation by only `previous_response_id`;
2. corrected full-history input with the same `prompt_cache_key` and no stateful
   ID;
3. a provider-supported visible correction appended to the stored chain;
4. WebSocket continuation where the server keeps prior state in memory.

Ask a deterministic question that distinguishes the original marker from the
corrected marker. Cached-token accounting alone cannot prove worldview
convergence on a stateful surface.

### Grok Build capture

After explicit CLI login, capture its request and determine whether it uses the
subscription proxy, public Responses, Chat Completions, gRPC, or another
protocol; whether it sends a cache routing identity; whether it replays full
history; and where it exposes cache usage. Do not transfer public API results to
this client without that capture.

## Next gate

The immediate blocker is operator-provided xAI authentication for one named
surface. The next evidence gate is `captured`, followed by a stateless
response-only alternating fork. Stateful Responses additionally requires a
worldview-reconciliation result.

## Sources

- [xAI prompt caching](https://docs.x.ai/developers/advanced-api-usage/prompt-caching)
- [How xAI prompt caching works](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/how-it-works)
- [What breaks xAI prompt caching](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/multi-turn)
- [Maximizing xAI cache hits](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/maximizing-cache-hits)
- [xAI cache usage and pricing](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/usage-and-pricing)
- [xAI prompt-caching best practices](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/best-practices)
- [xAI stateful Responses](https://docs.x.ai/developers/model-capabilities/text/generate-text)
