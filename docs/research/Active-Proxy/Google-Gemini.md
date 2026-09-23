---
title: Google Gemini Active-Proxy Evidence
status: Live access probe blocked before inference; cache experiment not started
last_updated: 2026-08-24
---

# Google Gemini Cache Behavior Under Response Rewriting

## Evidence metadata

| Field               | Value                                                          |
| ------------------- | -------------------------------------------------------------- |
| Provider            | Google Gemini                                                  |
| Target API surfaces | Interactions API and `generateContent`                         |
| Probed surface      | Gemini CLI authentication bootstrap                            |
| Research date       | 2026-08-24                                                     |
| Evidence level      | `docs_only`; live inference `access_blocked`                   |
| Model               | None selected because the request stopped before inference     |
| Third-party client  | Gemini CLI 0.50.0                                              |
| Transport           | Not captured                                                   |
| Continuation modes  | Stateful and stateless still require separate tests            |
| Authentication      | No configured CLI method, API key, Vertex, or Code Assist auth |
| Region              | Unknown                                                        |

Vertex AI is not covered by this dossier. It requires separate evidence because
endpoint routing, project/location isolation, usage schemas, data controls, and
explicit-cache support can differ from the Gemini Developer API.

## Decision summary

Google documents implicit prefix caching for Gemini 2.5 and newer models and a
cache-hit counter. It explicitly supports implicit caching in both stateless and
stateful Interactions conversations. This makes the cost impact measurable but
creates the same architectural caveat as other opaque continuation APIs: a
downstream response rewrite does not prove that a later
`previous_interaction_id` continuation sees corrected history.

The installed Gemini CLI was probed with a minimal headless JSON request. It
stopped locally with exit code 41 because no authentication method was
configured. No model request occurred, so this is an access result—not a cache
miss. Sibling retention, cache identity, exact matching granularity, implicit
TTL behavior, and request replay remain unknown. Active correction is
observe-only.

## Live access probe GG-ACCESS-001

### Method

The credential-safe inventory found Gemini CLI 0.50.0 but no `GEMINI_API_KEY`,
`GOOGLE_API_KEY`, Google Application Default Credentials, Vertex selection, or
user-level Gemini CLI `settings.json`. A minimal tool-free headless request used
JSON output and plan approval mode.

### Result

The CLI returned exit code 41 and instructed the operator to configure an auth
method or one of the supported environment-based authentication modes. This
happened before provider inference. The probe produced no token usage, cache-hit
field, model response, or MITM traffic that could qualify caching.

### Interpretation

- `access_blocked` means the environment cannot presently run the experiment.
- It does not mean `total_cached_tokens` was zero.
- A Gemini web-browser session, Gemini CLI Code Assist subscription, Gemini
  Developer API key, and Vertex AI credentials are distinct surfaces. Success on
  one must not be reported as evidence for another.
- Authentication requires an operator login or credential provisioning step and
  is outside this research turn's existing authority.

## Surface separation

| Surface                    | History model                                   | Cache mechanism | Primary Active Proxy question                                                  |
| -------------------------- | ----------------------------------------------- | --------------- | ------------------------------------------------------------------------------ |
| Interactions, stateful     | `previous_interaction_id`                       | Implicit only   | Does provider state preserve the original response despite downstream rewrite? |
| Interactions, stateless    | Full content supplied by client                 | Implicit only   | Do original and corrected prefix siblings coexist?                             |
| `generateContent` implicit | Client-supplied contents                        | Implicit        | What exact prefix and routing identity are reused?                             |
| `generateContent` explicit | Named cached-content object plus request suffix | Explicit object | Can only the uncached suffix contain corrected conversation history?           |

These are separate experiment tuples even when they use the same model.

## Primary documentation evidence

### GG-DOC-001 — Implicit caching and accounting

The current
[Gemini context-caching guide](https://ai.google.dev/gemini-api/docs/caching)
documents:

- implicit caching is enabled by default for Gemini 2.5 and newer models;
- it is supported in stateful and stateless conversation modes;
- large common content should be placed at the beginning of the prompt;
- requests should use similar prefixes in a short interval;
- cache hits are reported in `usage.total_cached_tokens`;
- model-specific minimum cacheable input lengths apply.

The wording establishes prefix reuse and a numeric hit signal. It does not state
that every eligible request is cached or establish whether multiple sibling
prefixes are retained.

### GG-DOC-002 — Stateful continuation

The guide identifies `previous_interaction_id` as the stateful Interactions
mechanism and says Interactions supports only implicit caching. A controlled test
must determine whether the provider reconstructs the assistant response it
originally stored. Until then, Active Proxy assumes a downstream rewrite alone
does **not** mutate provider state.

### GG-DOC-003 — Explicit cached content

[Gemini explicit context caching](https://ai.google.dev/gemini-api/docs/generate-content/caching)
documents named cache objects for `generateContent`, user-managed expiry, cache
metadata, and cached-token usage. Cached content is a prefix to the prompt and
cannot be edited in place except for TTL/expiry metadata.

Explicit cached content may protect a large stable system/repository prefix from
response rewrites in the later conversation suffix. It does not answer whether
implicit caching of that suffix retains siblings.

## Known cache contract

| Concept                | Field or mechanism            | Documented behavior                | Unresolved for Active Proxy                     |
| ---------------------- | ----------------------------- | ---------------------------------- | ----------------------------------------------- |
| Implicit hit count     | `usage.total_cached_tokens`   | Tokens served from cache           | Write visibility and exact matching granularity |
| Stateful continuation  | `previous_interaction_id`     | Continue provider-held interaction | Original versus corrected history               |
| Stateless continuation | Client-supplied history       | Implicit prefix caching supported  | Cache identity and sibling retention            |
| Explicit cache         | Named cached-content resource | Reusable prompt prefix with expiry | Interaction with growing tool history           |
| Minimum length         | Model-specific                | Currently documented per model     | Target model and actual threshold               |
| Implicit retention     | Provider managed              | Short-interval reuse recommended   | Exact TTL/refresh and capacity behavior         |

## Required MITM captures

After an operator configures one explicit authentication mode, capture each
surface independently. Do not copy a browser login into an API or CLI result.

Capture current Gemini CLI and minimal API clients for both Interactions and
`generateContent`:

- endpoint, API version, project/location dimensions, transport, compression,
  and stream framing;
- complete tools, system instruction, contents/interactions, reasoning, and
  generation settings;
- stateful IDs and whether the client also sends full prior content;
- function-call delta/final representations and function-response linkage;
- usage metadata locations and cumulative/final behavior;
- retry, resume, side conversation, subagent, and compaction behavior.

Subscription and API-key authentication paths may use different endpoints and
must not share a qualification result without capture evidence.

## Stateless sibling-fork experiment

Run the common original/corrected/original/corrected sequence against a stateless
surface with a prompt above the selected model's threshold. Record
`total_cached_tokens` for repeated corrected and original branches. Because no
write counter is currently documented for this surface, use a later reported read
as evidence that a prefix became available; do not infer writes from latency.

Repeat with:

- identical prompt and different project/API credential;
- identical inherited prefix and a new application branch ID;
- concurrent branches after a serial warm-up;
- different model and API surface;
- the documented retention interval once established.

## Stateful continuation experiment

Use one stateful interaction to obtain an assistant marker or harmless function
call, rewrite it downstream, and then continue in three ways:

1. `previous_interaction_id` plus only new input;
2. a provider-supported stateless request containing corrected full history;
3. an explicit visible correction appended after the stateful reference, if the
   API permits it.

Ask the model a deterministic question that distinguishes original from
corrected history, while also recording cache usage. The result determines
whether transparent correction is impossible, reconstructable, or requires a
visible correction on this surface.

## Explicit-cache experiment

Create a named cache containing only stable instructions/tools/repository
context. Keep mutable assistant/tool history outside the cache object. Verify
whether the stable explicit prefix remains billed as cached while alternating
original and corrected conversation suffixes. This may be the safest economic
layout for an integration Agent Harbor controls, but third-party clients may not
create cache objects in this form.

## Real function-call experiment

After stateless behavior is understood, correct one uniquely repairable function
argument and verify coherent stream serialization, unchanged function-call IDs,
actual execution, function response linkage, next-request replay, and cached-token
accounting. Run an independent stateful version; do not transfer the stateless
result.

## Open questions and next gate

- Which Gemini authentication surface should be provisioned first for the live
  experiment?
- Which Gemini surface and authentication path does current Gemini CLI use?
- Does it send full history, `previous_interaction_id`, or both?
- What request identity influences implicit-cache routing and isolation?
- Do original and corrected sibling prefixes remain readable?
- What is the implicit cache TTL and refresh behavior for the selected model?
- Are cache-hit fields exposed consistently in streamed and non-streamed output?
- How do explicit cached-content objects compose with mutable tool history?
- Do client retry, resume, side-conversation, and subagent features preserve the
  inherited prefix?

The immediate gate is operator-provided authentication for one named surface.
After that, the next gate is a separate `captured` result for each surface,
followed by `fork_verified` only for the stateless tuple. The stateful tuple also
requires a successful continuation-reconciliation experiment.

## Sources

- [Gemini context caching](https://ai.google.dev/gemini-api/docs/caching)
- [Gemini explicit context caching](https://ai.google.dev/gemini-api/docs/generate-content/caching)
