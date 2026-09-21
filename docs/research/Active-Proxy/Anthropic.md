---
title: Anthropic Active-Proxy Evidence
status: Documentation reviewed; unreviewed Claude Code sibling observation pending M13 reproduction
last_updated: 2026-08-24
---

<!-- cspell:words unreviewed -->

# Anthropic Prompt-Cache Behavior Under Response Rewriting

## Evidence metadata

| Field              | Value                                                             |
| ------------------ | ----------------------------------------------------------------- |
| Provider           | Anthropic                                                         |
| Tested surface     | Claude Code subscription backend with `claude.ai` authentication  |
| Untested surface   | Public Claude Messages API and hosted-cloud variants              |
| Research date      | 2026-08-24                                                        |
| Evidence level     | `docs_only`; unreviewed live sibling-retention observation        |
| Model              | Claude Code default main model; exact CLI label was malformed     |
| Third-party client | Claude Code 2.1.220                                               |
| Transport          | Not captured; result accounting came from Claude Code JSON output |
| Continuation mode  | Client-side full-history resume and `--fork-session`              |
| Authentication     | Claude Max subscription through `claude.ai`                       |
| Region             | Unknown                                                           |

This result intentionally does not generalize to the public Messages API,
Amazon Bedrock, Google Vertex AI, Microsoft Foundry, or another Claude hosting
surface. Authentication, routing, cache isolation, and automatic-cache support
can differ among those surfaces.

> **Reproducibility audit:** AN-EXP-001 is an unreviewed operator observation
> pending Active Proxy M13 reproduction. This checkout contains no referenced
> immutable experiment script revision, exact invocation, retained sanitized
> fixture/full log or digest, or independently reviewable retention/deletion
> record. The empty-capture deletion statement below is an operator account,
> not a retained deletion record. The numeric table cannot promote this tuple.

## Decision summary

The tested Claude Code subscription surface does **not** behave like a cache
with only one mutable latest conversation state. Two long child histories that
forked from one base remained simultaneously readable while requests alternated
between child A and child B:

- A read its complete 48,036-token cached prefix after B had been written;
- B then read its complete 46,636-token cached prefix after A was revisited;
- A then read its newly extended 48,087-token prefix after B was revisited.

The equalities in the provider-shaped usage counters are exact:

```text
base prefix       = 2,837 read + 26,791 created = 29,628
A first revisit   = 29,628 base + 18,408 A      = 48,036 read
B first revisit   = 29,628 base + 17,008 B      = 46,636 read
A second revisit  = 48,036 prior A + 51         = 48,087 read
```

This rejects the latest-only hypothesis for short-lived client-side forks on
this exact surface. It does not yet prove that a MITM-corrected assistant or tool
block is replayed byte-for-byte, nor that provider-opaque continuation can be
reconciled after a downstream rewrite. Silent correction therefore remains
observe-only for Anthropic.

## Unreviewed live operator observation AN-EXP-001

### Objective

Determine whether the backend retains both recent children of one common
conversation prefix, using cache accounting rather than latency as evidence.

### Controls

- Claude Code ran with `--safe-mode` and an explicitly empty tool set.
- All six inference calls used the same installed client, authenticated
  subscription, working directory, and default model selection.
- The base contained 2,200 deterministic inert ledger entries, 41,954
  characters in the saved user message.
- Each child contained 1,400 deterministic inert entries, 26,745 characters in
  the saved user message.
- The model was instructed to emit a short exact acknowledgement and use no
  tools.
- The base was created with a fresh session ID. Child A and child B were each
  created with `--resume <base> --fork-session`.
- All requests completed within 58 seconds, well inside the default five-minute
  cache lifetime.
- No account identifiers, session IDs, prompts, credentials, or raw provider
  traffic are committed.

Local transcript inspection found one base history and two full child histories;
the branches were not opaque server-only continuations. This establishes the
client-side history shape but is not a substitute for a network capture.

### Results — unreviewed operator observation pending M13 reproduction

| Sequence | Action                       | Uncached input | Cache creation | Cache read | Output | Elapsed |
| -------- | ---------------------------- | -------------: | -------------: | ---------: | -----: | ------: |
| 1        | Write common base            |              2 |         26,791 |      2,837 |     26 | 10.947s |
| 2        | Fork and write child A       |              2 |         18,408 |     29,628 |     23 |  6.837s |
| 3        | Fork and write child B       |              2 |         17,008 |     29,628 |     21 |  8.155s |
| 4        | Revisit A after writing B    |              2 |             51 |     48,036 |     13 |  9.494s |
| 5        | Revisit B after revisiting A |              2 |             49 |     46,636 |     13 |  9.086s |
| 6        | Revisit A after revisiting B |              2 |             40 |     48,087 |     12 |  8.015s |

The source of truth was Claude Code's JSON `usage` object:
`input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens`, and
`output_tokens`. Latency was recorded only as supporting diagnostics.

### Interpretation

The first A and B requests both read the same 29,628-token inherited prefix.
Each created a different child-sized suffix. If writing or revisiting one child
replaced the only usable recent state, the other child's next request could have
read at most the common 29,628-token prefix. Instead, each child read the exact
sum of its inherited prefix and its own prior creation. Alternation did not
collapse the cache to the last child.

The 51-token extension created on A was also present in A's next 48,087-token
read after an intervening B request. This is positive evidence of independently
advancing sibling checkpoints, not merely a common static-system-prompt hit.

### What AN-EXP-001 does not prove

- It did not modify a provider response in flight.
- The two child requests differed in their user ledger as well as in their
  generated acknowledgement, so this is not a response-only mutation test.
- It did not inspect `cache_control` placement on the wire.
- It did not qualify the public Messages API or any cloud-hosted Claude surface.
- It did not measure eviction, five-minute expiry, one-hour TTL, account or
  workspace isolation, concurrent write visibility, or the 20-block lookback
  boundary.
- It did not test thinking blocks, client tools, server tools, compaction,
  `/btw`, subagents, or a real corrected tool call.

## Capture status

A credential-bearing generic environment-proxy attempt produced zero HTTP flows;
the current bundled Claude runtime requires the repository's native connection
redirection path rather than that proxy arrangement. No endpoint or transport
claim is derived from the failed attempt. Its empty temporary capture directory
was deleted. A successful native MITM capture remains the next protocol gate.

## Primary documentation evidence

### AN-DOC-001 — Prefixes, writes, and lookback

The current
[Anthropic prompt-caching guide](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
documents:

- prompt order is `tools`, then `system`, then `messages`;
- a breakpoint writes a hash of the complete prefix ending at that block;
- changing any block at or before a breakpoint produces a different hash;
- reads walk backward for entries earlier requests wrote;
- each breakpoint has a 20-block lookback window;
- up to four breakpoints may be defined;
- top-level automatic caching moves one breakpoint forward as a conversation
  grows.

The live sibling result is consistent with this multiple-prefix contract. The
experiment does not reveal which breakpoint form Claude Code used.

### AN-DOC-002 — Usage accounting and cost

The same guide documents:

- `cache_creation_input_tokens` for newly written tokens;
- `cache_read_input_tokens` for tokens read from cache;
- `input_tokens` for input after the final breakpoint;
- five-minute writes at 1.25 times base input price;
- one-hour writes at two times base input price;
- reads at 0.1 times base input price;
- a default five-minute lifetime refreshed by use and an optional one-hour TTL.

These fields, surfaced by Claude Code JSON output, were the experiment's source
of truth.

### AN-DOC-003 — Exact matching and invalidation hierarchy

The guide documents exact matching through a breakpoint and an invalidation
hierarchy. Tool-definition changes invalidate tools, system, and messages;
system changes invalidate system and messages; message changes invalidate the
message suffix. A changed assistant tool-use block should therefore lose reuse
from the edit point forward while preserving eligible earlier prefixes. The
response-only mutation experiment must measure that rollback directly.

### AN-DOC-004 — Tool interactions

[Tool use with prompt caching](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching)
documents that client tool-use and result blocks participate in caching. It also
documents automatic cache writes on server-tool results inside one
provider-managed loop. A real Active Proxy test must begin with an ordinary
client tool; server-tool caching does not prove that a third-party agent received
or executed a correction.

## Known cache contract

| Concept          | Field or mechanism                      | Documented behavior                      | Live result or remaining question                  |
| ---------------- | --------------------------------------- | ---------------------------------------- | -------------------------------------------------- |
| Cache enablement | Top-level or block `cache_control`      | Automatic or explicit breakpoint caching | Live hits observed; client placement not captured  |
| Read window      | Breakpoint lookback                     | Up to 20 blocks per breakpoint           | Not boundary-tested                                |
| Breakpoint count | `cache_control`                         | Up to four                               | Client placement unknown                           |
| Read accounting  | `cache_read_input_tokens`               | Tokens retrieved from cache              | Exact sibling reads observed                       |
| Write accounting | `cache_creation_input_tokens`           | Tokens newly cached                      | Exact branch writes observed                       |
| TTL              | Default five minutes; optional one hour | Use refreshes default entry              | Only a sub-minute run tested                       |
| Isolation        | Provider/platform dependent             | First-party isolation documented         | Subscription workspace/account behavior unresolved |

## Next experiments

1. Capture the current Claude Code request through Agent Harbor's native
   connection redirector and record endpoint, transport, full-history payload,
   cache-control placement, and streaming usage shapes.
2. Change only one prior assistant text block in outbound history, then run
   original → corrected → original → corrected with the same inherited prefix.
3. Repeat with explicit breakpoints immediately before and after the changed
   block on the public Messages API.
4. Correct one harmless client-tool argument and verify coherent streaming,
   unchanged IDs, execution, tool-result linkage, next-request convergence, and
   cache accounting.
5. Test more than 20 appended blocks, concurrent sibling writes, five-minute
   expiry/refresh, one-hour TTL, compaction, `/btw`, subagents, and thinking.

The next promotion gate is a successful response-only MITM mutation. Anthropic
does not reach `fork_verified` or permit a correcting prototype from
AN-EXP-001 alone.

## Sources

- [Anthropic prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
- [Anthropic tool use with prompt caching](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching)
