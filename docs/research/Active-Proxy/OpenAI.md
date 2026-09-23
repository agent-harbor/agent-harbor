---
title: OpenAI Active-Proxy Evidence
status: Documentation reviewed; unreviewed ChatGPT Codex operator observation pending M13 reproduction
last_updated: 2026-08-24
---

<!-- cspell:words unreviewed -->

# OpenAI Prompt-Cache Behavior Under Response Rewriting

Research date: 2026-08-24

Evidence level: `docs_only`. The ChatGPT Codex full-history result below is an
unreviewed operator observation, not retained `fork_verified` evidence.

> **Reproducibility audit:** the numeric live-result table is pending Active
> Proxy M13 reproduction. This checkout contains no referenced immutable
> mutation-shim/script revision, exact invocation, retained sanitized
> fixture/full log or digest, or raw-capture retention/deletion record for that
> run. The values may guide experiment design but MUST NOT promote a provider
> tuple or enable correction until M13 produces and reviews those artifacts.

This dossier does not qualify Azure OpenAI or other hosted OpenAI-compatible
services. Each distinct cache namespace, endpoint family, and continuation mode
requires separate evidence.

## Executive conclusion

OpenAI does **not** behave as though each session has only one mutable, latest
KV-cache state. Current GPT-5.6 prompt caching can retain and reuse multiple
exact prompt prefixes for the same cache key. A response rewrite therefore does
not invalidate the whole session cache or evict the unmodified branch.

It does impose a localized first-use penalty:

1. The first request containing the corrected history can reuse only a cached
   breakpoint before the changed assistant item.
2. The corrected suffix is processed and becomes a new cacheable prefix.
3. The next request on the corrected branch can reuse that new prefix.
4. An older, unmodified sibling prefix remains reusable while it is retained.

This was observed in an operator run against the live ChatGPT Codex backend by alternating between
an original history and a history in which one earlier assistant item was
rewritten. Both sibling histories continued to report cache reads.

The result supports the proposed error-correction proxy, but with two important
conditions:

- Preserve the provider's `prompt_cache_key` or other cache-affinity value.
- Treat stateful `previous_response_id` clients separately. Rewriting bytes sent
  to the agent does not rewrite response state already stored by the provider.

## Scope and terminology

This report covers OpenAI prompt caching, with a live experiment using:

- Codex CLI 0.144.1 on Windows;
- `gpt-5.6-sol`;
- ChatGPT subscription authentication;
- `wss://chatgpt.com/backend-api/codex/responses`;
- Agent Harbor's mitmproxy capture infrastructure, extended locally to record
  WebSocket frames.

"Prompt cache" means reuse of inference computation for an exact rendered
prompt prefix. It is distinct from:

- stored Responses API objects and `previous_response_id`;
- durable conversation/session history;
- client-side session JSONL files;
- response or semantic-result caching.

The experiment establishes behavior at the ChatGPT Codex backend. The public
API mechanics and prices below come from the OpenAI API documentation. No
`OPENAI_API_KEY` was available in the test environment, so public-API billing
was not measured directly.

## Documented OpenAI behavior

### GPT-5.6 and later

The current [OpenAI prompt-caching guide](https://developers.openai.com/api/docs/guides/prompt-caching)
documents the following model:

- A cacheable prefix is at least 1,024 rendered tokens.
- Matching is exact through an eligible cache breakpoint.
- The default implicit breakpoint is the latest user or tool message.
- Earlier eligible breakpoints in an append-only conversation remain available
  for reads.
- A request can create at most four new cache writes. Breakpoints from earlier
  turns are read-only candidates rather than being rewritten.
- The guide currently says reads consider the latest 50 conversation
  breakpoints and choose the longest matching prefix.
- A stable `prompt_cache_key` is required for the more reliable GPT-5.6
  matching path. OpenAI recommends approximately 15 requests/minute or less per
  key.
- The default and currently only `prompt_cache_options.ttl` value is `30m`.
  Use refreshes the prefix's 30-minute lifetime, although the provider may keep
  it longer.
- Cache reads are billed at 0.1 times uncached input, and GPT-5.6 cache writes
  at 1.25 times uncached input.

The current Responses API reference says the service considers the latest 80
breakpoints, while the caching guide says 50. This appears to be a documentation
rollout inconsistency. Code must not depend on either exact limit until OpenAI
resolves it. The important and consistent property is that the lookup set has
multiple breakpoints, not just the latest state.

Tool definitions, tool ordering, schemas, messages, images, and files can all
contribute to the rendered prefix. A cache key improves routing; it does not
make different prefixes equivalent.

### Earlier models

For earlier supported models, caching is automatic and best-effort rather than
explicit-breakpoint based. The documented minimum varies from 1,024 to 2,048
tokens, and cache hits occur in 128-token increments. In-memory entries normally
remain active for 5-10 minutes of inactivity and at most one hour. Supported
models can request extended retention up to 24 hours.

These models still use exact-prefix matching. A response rewrite therefore has
the same qualitative effect: it rolls the first corrected request back to the
longest available identical prefix rather than invalidating unrelated earlier
prefixes.

### Codex request construction

OpenAI's [description of the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/)
confirms that Codex normally reconstructs and sends its conversation input and
depends heavily on exact prompt-prefix caching. It calls out tool changes,
model changes, working-directory changes, and inconsistent tool ordering as
cache breakers.

The captured Codex request used:

```text
model:             gpt-5.6-sol
store:             false
stream:            true
prompt_cache_key:  <Codex thread UUID>
```

Each CLI invocation made two Responses calls on one WebSocket connection. The
first built plugin/bootstrap state. The actual turn then referred to that
bootstrap call with `previous_response_id`. The conversation itself was still
present in the actual request's `input` list.

Two independent one-shot Codex runs used different thread UUIDs as cache keys.
They both reported zero cached tokens even though the model-visible prompt was
otherwise the same. Cache-affinity lineage is therefore a material part of
fork behavior, not an incidental metadata detail.

## Unreviewed live fork operator observation

### Question under test

The experiment distinguished these hypotheses:

- **Latest-only:** processing corrected history replaces or evicts the latest
  original cache state, so switching back to the original history misses.
- **Multi-prefix:** original and corrected sibling prefixes coexist, so either
  branch can be revisited and can report a cache read.

### Method

The test created one Codex thread with a stable cache key and several short
turns. A later user message included roughly 3,200 tokens of inert padding to
make rollback size measurable.

For corrected-branch requests, the MITM changed one prior assistant message
from `ACK1` to the same-length `MUT1` inside the outbound `response.create`
WebSocket frame. It changed only an assistant `output_text` block, not the user
instruction that had requested `ACK1`.

Changing the subsequent request is provider-observationally equivalent to
changing the earlier response before it reached the agent: prompt-cache lookup
depends on the history in the next provider request. The local mutation shim
reapplied the correction on every corrected-branch request, just as an agent
that had received the corrected response would replay it in its history.

The test then alternated:

1. original history;
2. first corrected request;
3. second corrected request;
4. original history again;
5. corrected history again.

Usage was read from each provider `response.completed` event, not inferred from
latency.

### Results — unreviewed operator observation pending M13 reproduction

The table excludes the separate plugin/bootstrap call, which was 10,663
uncached input tokens on these invocations.

| Actual inference request                     | Input tokens | Cached tokens | Interpretation                                |
| -------------------------------------------- | -----------: | ------------: | --------------------------------------------- |
| New one-shot thread A                        |       14,768 |             0 | Cold, unique cache key                        |
| New one-shot thread B                        |       14,768 |             0 | Same prompt, different cache key              |
| Same-thread ordinary turn                    |       15,370 |        15,104 | Normal append-only hit                        |
| Original branch with new padded user message |       18,602 |        15,104 | Old prefix read; new suffix processed         |
| Corrected branch, first request              |       18,626 |        15,104 | Rewrite rolled back to pre-change breakpoint  |
| Corrected branch, second request             |       18,649 |        18,176 | Corrected prefix now reused                   |
| Revisit original branch                      |       18,671 |        18,176 | Older original prefix survived corrected fork |
| Revisit corrected branch                     |       18,695 |        18,176 | Corrected prefix survived original revisit    |

This rejects the latest-only hypothesis. At least two sibling 18,176-token
prefix entries remained usable under the same cache key, along with their
15,104-token ancestor.

The ChatGPT subscription endpoint returned `cache_write_tokens: 0` even though
the next requests demonstrably read newly cached prefixes. That field cannot be
used to infer write absence on this internal endpoint. Public GPT-5.6 API
billing must be validated with an API-key experiment against
`api.openai.com/v1/responses`.

## Answers to the design questions

### Does altering a response invalidate the server-side cache?

It invalidates matching only from the first changed model-visible token through
the candidate breakpoint. It does not invalidate the identical ancestor prefix
and did not evict the unmodified sibling branch in the live test.

For GPT-5.6 implicit caching, changing an assistant tool call will commonly
fall back to the preceding user/tool-message breakpoint. A subsequent tool
result or user message creates a breakpoint on the corrected history for later
requests.

### Are older recent states active, or only the latest output?

Older recent states can be active. Multi-breakpoint lookup is documented, and
the unreviewed operator run observed alternating original and corrected
histories. M13 must reproduce the latter before it is verified evidence.

This is an externally observable statement about reusable prompt prefixes. It
does not imply any particular internal GPU allocation or that every prefix is
guaranteed to survive capacity eviction.

### Do short forks trash the cache?

Not when they preserve the same cache-affinity key and exact inherited prefix.
A fork adds a sibling entry and retains access to its ancestor and other recent
siblings, subject to TTL, routing, breakpoint-window, capacity, organization,
model, and rate constraints.

The client can nevertheless make a provider-capable fork miss by assigning a
new `prompt_cache_key`. Current Codex captures show the thread UUID used as the
key. The [Codex app-server protocol](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md)
says `thread/fork` creates a new thread and a new session-tree root, whereas
spawned subagents now have source tests that preserve their parent's session ID
as `prompt_cache_key`. `/btw` and other side-conversation implementations must
be measured at their actual request boundary; "fork" alone does not guarantee
cache lineage.

### What about `previous_response_id`?

This is the main architectural exception.

If the client sends full corrected history, as Codex did in this experiment,
the provider sees the corrected assistant item and can cache the new prefix.

If a client instead sends only `previous_response_id` plus new input, the
provider reconstructs the prior response from its stored original state. A
proxy's downstream rewrite does not mutate that server-side object. The proxy
must then choose among:

- append an explicit correction in the new input;
- replace stateful continuation with a reconstructed stateless request;
- keep provider-original history for the cached prefix and append a compact
  effective-action correction after it;
- decline transparent rewriting for that client/API mode.

Stateless reconstruction can require reasoning items, encrypted content, tool
call IDs, and exact request settings. It must not be assumed safe generically.

## Cost model

Let:

- `D` be tokens between the first changed token and the old longest reusable
  breakpoint;
- `H` be total history tokens on a later repair turn.

For GPT-5.6 API pricing, the first corrected request changes those `D` tokens
from a 0.1-times cache read to, at worst, a 1.25-times cache write. Its maximum
incremental input cost is approximately:

```text
1.15 * D uncached-input-token equivalents
```

For earlier models without the GPT-5.6 write premium, the analogous increment
is approximately `0.9 * D`.

In the experiment, the artificial padding made `D` about 3,072 cached tokens.
That is intentionally pessimistic for a small command correction. A real tool
normalization may change only the tool-call arguments and the immediately
following tool result, making `D` hundreds rather than thousands of tokens.

Avoiding one LLM repair iteration saves its input and output. Even a mostly
cached repair request costs roughly `0.1 * H` input equivalents on GPT-5.6,
plus output and any new cache write. The correction is economically favorable
when the avoided repair work exceeds the one-time branch penalty. This should
be measured per correction class rather than assumed.

Large tool outputs after the rewritten call are the main risk. They enlarge
`D` until a corrected-history breakpoint is written. The proxy should track
actual cache reads/writes and disable correction classes whose measured cache
penalty exceeds their avoided-retry benefit.

## Implications for Agent Harbor's proxy

### Reuse the existing response-transformation seam

Agent Harbor already changes provider responses for Outbound Secret Shielding.
The response rehydration component transforms non-streaming response bodies and
incrementally transforms SSE bytes before they reach the agent. The HTTP/1.1
and HTTP/2 MITM loops already separate upstream/captured bytes from downstream
bytes.

The WebSocket path in `crates/llm-api-proxy/src/mitm.rs` currently observes an
upstream message and then forwards the same message downstream. A general
response-transformer interface belongs between those operations, with an
equivalent structured SSE implementation.

### Keep two views and a rewrite ledger

For every correction, retain:

- provider-original response bytes;
- agent-delivered corrected bytes;
- the deterministic correction rule and version;
- affected response/output item and `call_id`;
- the command actually executed or file actually written;
- provider usage and cache metrics.

The agent can receive the corrected view while audit, replay, support bundles,
and provider billing retain the distinction. "Pretend the model was correct"
must be a model-visible behavior, not destruction of forensic evidence.

### Transform complete logical items

OpenAI Responses streaming can repeat tool arguments across delta, done,
output-item, and completed events. Rewriting only one representation creates an
internally inconsistent stream.

For tool corrections, buffer at least one complete function-call output item,
validate and normalize its JSON arguments, and re-emit a consistent sequence.
Preserve item IDs, `call_id`, ordering, status, and unrelated events. Provider
usage remains authoritative for billed tokens even if corrected downstream
text tokenizes differently.

### Preserve cache-affecting request structure

Do not change these unless the correction requires it:

- `prompt_cache_key`;
- model and reasoning settings;
- tool definitions and ordering;
- structured-output schemas;
- prompt-cache options and breakpoints;
- stable instruction and environment ordering.

Use the same cache lineage for a short-lived branch unless traffic exceeds the
documented per-key guidance. A branch ID can remain separate application
metadata.

### Gate correction by continuation mode

Before enabling response rewriting, classify the client as:

- full-history/stateless replay;
- full-history plus short-lived `previous_response_id` chaining;
- provider-stateful continuation;
- unknown.

Transparent worldview replacement is naturally compatible with the first
class. Other classes need a tested request-side reconciliation strategy.

### Start with deterministic, low-semantic-risk corrections

Good initial candidates include:

- JSON-schema/type correction that has one unambiguous representation;
- canonical CLI flag spelling from a versioned grammar;
- an allowlisted environment wrapper such as `direnv exec` or `repro exec`
  when project detection is deterministic;
- formatting an exact generated-file payload with a pinned formatter.

Command correction must parse an argument vector or shell AST. It must not use
unquoted string concatenation, and it must preserve shell redirection,
pipelines, working directory, environment, and exit semantics. Ambiguous or
meaning-changing corrections should be surfaced to the agent rather than
silently applied.

## Recommended follow-up experiments

1. Repeat the matrix against `api.openai.com/v1/responses` with an API key and
   record both `cached_tokens` and `cache_write_tokens` for actual billing.
2. Replace the text marker with a real streamed function call, correct one
   typed argument, execute it, and confirm that the next provider request
   contains consistent corrected tool-call and tool-result items.
3. Test non-streaming JSON, SSE over HTTP/1.1, SSE over HTTP/2, and WebSocket
   transports with the same logical transcript.
4. Test a genuinely stateful `previous_response_id` client and decide whether
   Agent Harbor appends corrections or reconstructs stateless history.
5. Measure actual `/btw`, `/side`, `thread/fork`, time-travel, and subagent
   requests, including their `prompt_cache_key` lineage.
6. Run a 30-minute TTL refresh test and a breakpoint-depth test once OpenAI
   resolves the current 50-versus-80 documentation discrepancy.
7. Apply the same method to Anthropic, Google Gemini, and other target
   providers, using provider-reported cache accounting rather than latency
   alone.

## Source summary

- [OpenAI prompt caching guide](https://developers.openai.com/api/docs/guides/prompt-caching)
- [OpenAI Responses API create reference](https://developers.openai.com/api/reference/cli/resources/responses/methods/create)
- [OpenAI: Unrolling the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/)
- [OpenAI data controls and prompt-cache retention](https://developers.openai.com/api/docs/guides/your-data#default-usage-policies-by-endpoint)
- [Codex app-server thread and fork protocol](https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md)
- [Codex prompt-cache-key source test](https://github.com/openai/codex/blob/main/codex-rs/core/tests/suite/prompt_cache_key.rs)
