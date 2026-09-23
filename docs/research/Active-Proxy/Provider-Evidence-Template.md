---
title: Active Proxy Provider Evidence Template
status: Template
last_updated: 2026-08-24
---

# Provider Name and API Surface

## Evidence metadata

| Field                           | Value           |
| ------------------------------- | --------------- |
| Provider                        | TODO            |
| API surface and endpoint family | TODO            |
| Research date                   | TODO            |
| Evidence level                  | `planned`       |
| Model and version               | TODO            |
| Third-party client and version  | TODO            |
| Transport                       | TODO            |
| Continuation mode               | TODO            |
| Authentication mode             | TODO            |
| Region                          | TODO or unknown |

Evidence levels are `planned`, `docs_only`, `captured`, `fork_verified`,
`tool_verified`, and `production_eligible`. Assign a level to the exact tuple
above, not to the provider as a whole.

## Decision summary

State only externally established results:

- whether a corrected history can reach the provider;
- the longest prefix reused on the first corrected request;
- whether the corrected prefix is reusable on its second request;
- whether the original sibling remains reusable afterward;
- whether stateful continuation reconstructs provider-original history;
- the measured incremental cost and latency;
- whether a real corrected tool call converges with execution and the next
  request.

Unknown answers remain explicitly unknown.

## Surface map

List every materially distinct API and client surface. Create a separate dossier
when the cache namespace, continuation protocol, or usage schema differs.

| Surface | Endpoint | Transport | History construction | Cache mechanism | Separate experiment? |
| ------- | -------- | --------- | -------------------- | --------------- | -------------------- |
| TODO    | TODO     | TODO      | TODO                 | TODO            | Yes                  |

## Primary documentation evidence

### Claim registry

| Evidence ID  | Claim | Source and section        | Verified date | Confidence |
| ------------ | ----- | ------------------------- | ------------- | ---------- |
| `PR-DOC-001` | TODO  | Primary documentation URL | TODO          | Documented |

Record documentation disagreements as separate rows. Do not collapse them into
one asserted value.

### Cache contract fields

| Concept               | Request/response field | Documented semantics | Unknowns |
| --------------------- | ---------------------- | -------------------- | -------- |
| Cache affinity        | TODO                   | TODO                 | TODO     |
| Cache breakpoint      | TODO                   | TODO                 | TODO     |
| Cache read tokens     | TODO                   | TODO                 | TODO     |
| Cache write tokens    | TODO                   | TODO                 | TODO     |
| Uncached input tokens | TODO                   | TODO                 | TODO     |
| TTL/retention         | TODO                   | TODO                 | TODO     |
| Stateful continuation | TODO                   | TODO                 | TODO     |

## Client source and request-construction evidence

For open-source clients, cite the exact source revision and code that constructs:

- conversation history;
- provider cache-affinity fields;
- side conversations, forks, retries, and subagents;
- compaction;
- tool calls and tool results;
- stateful response or interaction identifiers.

Source inspection is evidence of client intent, not proof of provider behavior.

## Sanitized MITM observations

Document request and response shapes without credentials or private content.

| Evidence ID  | Observation | Sanitized artifact | Trials | Confidence |
| ------------ | ----------- | ------------------ | -----: | ---------- |
| `PR-CAP-001` | TODO        | TODO               |   TODO | Observed   |

At minimum record:

- endpoint, method, negotiated protocol, content type, compression, and stream
  framing;
- model, cache, continuation, tool, and reasoning fields;
- tool-call delta/done/completed representations;
- usage locations and whether reads/writes are final or cumulative;
- which request bytes are replayed on the next turn.

## Controlled cache-fork experiment

### Hypotheses

- **Latest-only:** the corrected request replaces or evicts the original latest
  reusable state.
- **Multi-prefix:** original and corrected sibling prefixes coexist for at least
  the experiment window.
- **Ancestor-only:** both branches can reuse their common ancestor, but neither
  sibling suffix is retained or addressable.

### Transcript construction

Use one stable cache-affinity identity and a deterministic transcript long
enough to exceed the provider's caching threshold. Put inert padding after the
item that will be changed so rollback is visible in usage accounting. Change one
same-size assistant text marker first; repeat later with a real tool argument.

### Required sequence

1. cold baseline;
2. ordinary append-only turn;
3. original branch with a new padded suffix;
4. first corrected request;
5. second corrected request;
6. revisit original branch;
7. revisit corrected branch;
8. identical request with a different cache-affinity identity;
9. concurrent sibling creation after cache availability is established;
10. repeat after the documented TTL and after a refresh.

### Results

| Request           | Input | Cache read | Cache write | Uncached | Output | Interpretation |
| ----------------- | ----: | ---------: | ----------: | -------: | -----: | -------------- |
| Cold              |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Ordinary hit      |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Original padded   |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Corrected first   |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Corrected second  |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Original revisit  |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |
| Corrected revisit |  TODO |       TODO |        TODO |     TODO |   TODO | TODO           |

Do not infer a cache hit from latency. Explain missing, zero, delayed, or
internally inconsistent usage fields.

## Stateful-continuation experiment

Test the provider's opaque continuation mechanism independently:

1. obtain response or interaction state from an original response;
2. rewrite the downstream response;
3. continue using only the opaque state reference plus new input;
4. determine whether the model sees provider-original or corrected history;
5. try the provider-supported full-history or explicit-correction alternative;
6. measure cache, correctness, reasoning-item, and billing effects.

Transparent correction remains disabled if provider-original history is
reconstructed and no qualified reconciliation strategy exists.

## Real tool-call correction

Use a harmless local tool with one schema-invalid but uniquely repairable
argument. Verify:

- every streamed representation is corrected consistently;
- provider IDs and call IDs are unchanged;
- no partial eligible item reaches the agent;
- the corrected action, not the original, executes;
- the result is attached to the corrected call;
- the next request carries corrected history;
- cache accounting matches the text-marker experiment qualitatively;
- cancellation, disconnect, retry, duplicate, and parallel-call paths are safe.

## Cost analysis

Record provider-specific read, write, ordinary input, output, and storage prices
as dated inputs. Calculate the first-branch penalty from measured fields, then
compare it with an uncorrected control that requires a repair turn. Report token,
currency, latency, and task-success deltas separately.

## Client feature matrix

| Feature           | Cache identity preserved? | Exact inherited prefix? | Corrected history replayed? | Evidence |
| ----------------- | ------------------------- | ----------------------- | --------------------------- | -------- |
| Ordinary turn     | TODO                      | TODO                    | TODO                        | TODO     |
| Retry             | TODO                      | TODO                    | TODO                        | TODO     |
| Side conversation | TODO                      | TODO                    | TODO                        | TODO     |
| Fork/time travel  | TODO                      | TODO                    | TODO                        | TODO     |
| Subagent          | TODO                      | TODO                    | TODO                        | TODO     |
| Compaction        | TODO                      | TODO                    | TODO                        | TODO     |

## Failure and adversarial cases

Cover malformed frames, invalid JSON, duplicate keys, overlong items, deep
nesting, interleaved parallel calls, unknown events, cancellation, reconnect,
replay, compression, provider errors, rate limits, and mid-stream disconnects.

## Artifact hygiene

- Raw captures: location, protection, deletion date, and byte/file counts.
- Sanitized fixtures: paths and sanitization review.
- Test scripts/addons: paths, revisions, and invocation.
- Credentials: prove no secret values or auth metadata remain.
- Logs: one unique full log per trial or automated test.

## Open questions and next gate

List each unknown, the smallest experiment that resolves it, the required
credential/budget, and the promotion gate it blocks.
