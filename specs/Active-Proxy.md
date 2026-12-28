---
title: Active Proxy — Deterministic LLM Output Correction
status: Draft
last_updated: 2026-12-16
---

<!-- cspell:words syncq systen argv callid direnv NDJSON prewarmed QuickJS redirections reparsed reprobuild Reprobuild shellwords unreviewed Wasmtime worldview -->

# Active Proxy — Deterministic LLM Output Correction

## Summary

The Active Proxy is an opt-in extension of Agent Harbor's LLM API proxy. It
validates selected model output items and can replace a technically invalid item
with one deterministic, policy-approved correction **before the third-party
agent receives or executes it**.

The initial target is tool use, not prose. Examples include:

- correcting a tool argument whose only valid representation is determined by
  the declared JSON Schema;
- canonicalizing a CLI flag or value against a versioned command grammar;
- wrapping a command in an already-approved project environment such as
  `repro exec -- ...` or `direnv exec ...`;
- formatting file content carried by a file-write tool before the write occurs.

The purpose is to remove low-level repair turns from the agent loop. The agent
executes the corrected action, records the corrected action in its history, and
continues as if the provider had emitted that action. Provider-original bytes
remain available to the trusted audit path; the fiction applies only to the
agent's model-visible worldview.

This feature builds on the response interception already required by
[LLM Request Capture](LLM-Request-Capture.md), the response transformation used
by [Outbound Secret Shielding](Outbound-Secret-Shielding.md), and the
complete-tool-call gate specified by
[Proxy-Driven Command Routing](Proxy-Driven-Command-Routing.md). Programmable
rules use the existing [Extensions](Extensions.md) installation and enablement model,
but have a dedicated response-correction protocol rather than extending the
UI-focused [Plugin Framework](Plugin-Framework.md) wire contract.

## Authoritative requirements

Stated by the operator on 2026-12-16, relayed by agy-cloud-mgr (Track F6;
operator-requests ledger R81 is the fleet-side half). Namespace `AP`. Only the
operator changes these; the design below serves them.

### AP-AREQ1: Synchronous questions can be rewritten into asynchronous ones

An opt-in option of the LLM proxy turns a question tool call the model makes
(`AskUserQuestion`, `ask_question`, `request_user_input`, …) into a submission
to the asynchronous question system. The agent is told, as that call's result,
that its question will be answered asynchronously, with its id and how to query
its status. Off by default. Operator, verbatim: "I wonder if we can add an
option to the LLM proxy to rewrite the synchronous question asking to our new
async systen which should notify the asking agent that they question will be
answered asynchronously (and give them pointers for querying its status)".
_Why:_ a blocking question stalls the agent until a person is at its terminal;
the asynchronous system routes the question to whoever answers and lets the
agent continue. _Observed:_ with the option on, Claude Code's `AskUserQuestion`
reaches the agent as a `Bash` call of `fleet-ask submit-from-tool`, whose
output (the question id and status pointers) is the tool result the model
reads next; with it off, the agent shows its own question dialog as before.
Design: [Asynchronous question rewrite](#asynchronous-question-rewrite).

## Goals

- Prevent deterministic, technically invalid model output from consuming an
  additional LLM repair turn.
- Make the corrected action, its actual execution, the agent-visible transcript,
  and the next provider request agree exactly.
- Preserve the longest reusable provider prompt-cache prefix and cache-affinity
  identity whenever a correction creates a short-lived history fork.
- Support HTTP JSON, SSE over HTTP/1.1 or HTTP/2, and WebSocket transports without
  exposing an internally inconsistent stream to the agent.
- Keep correction rules deterministic, versioned, auditable, bounded, and safe
  to run on untrusted model output.
- Qualify support separately for each provider, API surface, model family,
  third-party client, transport, and continuation mode.
- Measure whether each correction class saves retries, latency, context, and
  money after accounting for cache-write and cache-miss penalties.

## Non-goals

- Improving or rewriting ordinary prose, reasoning, plans, or subjective code
  choices.
- Guessing missing semantic values, changing the model's intent, or silently
  choosing among multiple valid repairs.
- Mutating response objects already stored inside a provider.
- Treating a successful schema parse as proof that a command is safe to execute.
- Replacing sandbox, permission, egress, secret-shielding, or command-routing
  policy.
- Running arbitrary repository-provided correction code inside the proxy, or
  treating a subprocess boundary by itself as a security sandbox.
- Claiming that all providers, models, agents, or continuation APIs share the
  same caching behavior.
- Hiding the provider-original output from trusted audit and incident-response
  systems.

## Terminology

- **Provider-original item:** the logical response item reconstructed from the
  bytes emitted by the LLM provider.
- **Agent-delivered item:** the item serialized by the proxy and delivered to the
  third-party agent. It equals the original unless a rule is applied.
- **Effective action:** the command, file write, or other operation the agent
  actually executes.
- **Correction rule:** a deterministic validator and transformer with a stable
  identifier, version, eligibility conditions, and output invariants.
- **Correction point:** the first model-visible token or structured field that
  differs between provider-original and agent-delivered history.
- **Worldview convergence:** agreement among the delivered item, effective
  action, tool result, and the history in the next provider request.
- **Continuation mode:** how a client supplies prior turns: full-history replay,
  mixed replay plus a provider response identifier, or provider-stateful opaque
  continuation.
- **Provider profile:** the evidence-qualified behavior for one provider/API,
  model family, client, transport, and continuation-mode tuple.
- **Mutation target:** a typed field that a plugin may replace, such as a
  command argument vector or the complete content argument of a file-write
  tool.
- **Write set:** the exact mutation targets declared by a rule. The host rejects
  a proposal that writes outside this set.
- **Item transaction:** the provider-original item, every private candidate
  revision, final validation, and the single commit or rollback decision.

## Evidence-backed design assumptions

Provider caching is an observable API behavior, not a portable internal KV-cache
contract. Active Proxy therefore depends only on reported cache accounting and
repeatable request behavior.

### OpenAI

OpenAI documents exact matching at eligible prompt breakpoints, reuse of earlier
breakpoints in an append-only conversation, selection of the longest matching
prefix, a stable `prompt_cache_key`, and separate `cached_tokens` and
`cache_write_tokens` accounting. Its guide currently says the latest 50
breakpoints are considered, while the Responses API reference says 80; no
implementation may depend on the exact number. The common property is that more
than one prior breakpoint can be readable.

The OpenAI guide also documents a 0.1-times cached-read rate and a 1.25-times
cache-write rate for GPT-5.6. The first request on a corrected branch may
therefore pay to write the changed suffix, while later requests can read the new
prefix. See the
[OpenAI prompt-caching guide](https://developers.openai.com/api/docs/guides/prompt-caching)
and
[Responses create reference](https://developers.openai.com/api/reference/cli/resources/responses/methods/create).

OpenAI's description of the Codex loop confirms that exact prefix stability is
important and that Codex prefers appending configuration changes instead of
editing earlier history. See
[Unrolling the Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/).

An unreviewed operator run on the live ChatGPT Codex backend reported that an
original and a one-item-corrected sibling history remained cache-readable under
one stable cache key. The repository does not retain the complete reproducibility
artifacts required to call that result `fork_verified`; M13 must reproduce it.
The public Responses API also requires its own billing experiment.

### Anthropic

Anthropic documents exact cached-prefix matching, a `tools` → `system` →
`messages` hierarchy, up to four breakpoints, a 20-block lookback per
breakpoint, and explicit cache read/write usage fields. It also documents a
1.25-times write and 0.1-times read multiplier for the default five-minute
cache. See
[Anthropic prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
and
[tool use with prompt caching](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching).

An unreviewed operator observation on the Claude Code subscription backend
reported that two client-side full-history children remained cache-readable
while requests alternated A → B → A, with reads apparently including each
child's distinct prior cache creation. The repository does not retain the
reproducibility artifacts needed to verify that result. This surface therefore
remains `docs_only` pending M13 reproduction; a response-only MITM fork and
tool-call convergence test are still required before silent correction.

### Google Gemini

Google documents implicit prefix caching for Gemini 2.5 and newer models in
both stateful (`previous_interaction_id`) and stateless modes, with cache-hit
tokens reported as `usage.total_cached_tokens`. The Interactions API does not
support explicit cache objects, while `generateContent` does. This establishes
measurement fields and two materially different continuation surfaces, but not
sibling-prefix retention. Both must be tested separately before correction is
enabled. See
[Gemini context caching](https://ai.google.dev/gemini-api/docs/caching)
and
[Gemini explicit context caching](https://ai.google.dev/gemini-api/docs/generate-content/caching).

The current Gemini CLI access probe stopped before inference because no Google
authentication mode was configured. That is an access blocker, not a cache
miss, and provides no sibling-retention evidence.

### xAI

xAI documents automatic exact-prefix caching, sticky per-server routing through
`x-grok-conv-id` for Chat Completions or `prompt_cache_key` for Responses, and
cache reads in `cached_tokens`. It explicitly shows that editing an earlier
assistant message breaks reuse from that edit forward and warns that cache
entries are best-effort and subject to eviction. See
[xAI prompt caching](https://docs.x.ai/developers/advanced-api-usage/prompt-caching),
[cache routing](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/maximizing-cache-hits),
and
[cache accounting](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/usage-and-pricing).

xAI also supports provider-stateful Responses continuation through
`previous_response_id`; a downstream rewrite does not change that stored
provider-original history. The installed Grok Build client stopped before
inference because it was not signed in, so xAI sibling retention remains
unmeasured.

### Qualification baseline

| Provider surface                                   | Current evidence                                                      | Active correction status              |
| -------------------------------------------------- | --------------------------------------------------------------------- | ------------------------------------- |
| OpenAI ChatGPT Codex backend, full-history replay  | Documentation plus unreviewed operator response-fork observation      | Observe only pending M13 reproduction |
| OpenAI public Responses API                        | Documentation only for billing fields; live fork billing not measured | Observe only                          |
| Anthropic Claude Code subscription, full history   | Docs plus unreviewed operator sibling-retention observation           | `docs_only`; observe pending M13      |
| Anthropic public Messages API                      | Documentation only                                                    | `docs_only`; observe only             |
| Google Gemini Interactions API                     | Documentation only; stateful continuation; auth-blocked live probe    | Observe only                          |
| Google Gemini `generateContent`                    | Documentation only; auth-blocked live probe                           | Observe only                          |
| xAI Chat Completions and full-history Responses    | Documentation only; auth-blocked live probe                           | Observe only                          |
| xAI stateful Responses and Grok Build subscription | Documentation only; provider state or uncaptured client; auth-blocked | Observe only                          |

This table is a dated baseline, not a permanent provider guarantee. Runtime
support is governed by the exact provider-profile revision shipped with Agent
Harbor.

## Core invariants

### Worldview convergence

For every applied correction, all of the following MUST describe the same
logical action:

1. the complete item delivered to the agent;
2. the entry registered with proxy-driven command routing;
3. the action the agent actually executes;
4. the associated tool-result item and its identifiers;
5. the assistant/tool history in the next provider request.

If the proxy cannot prove convergence, it MUST NOT claim transparent correction.
It either forwards the original item, blocks the item under an explicitly
configured enforcement policy, or uses a provider-qualified visible correction
strategy.

### Provider-original immutability

The original provider item is immutable audit evidence. A correction creates a
second view; it never overwrites the first view in trusted capture storage.
Normal AHR exports follow the redaction and plaintext-storage policy in
[LLM Request Capture](LLM-Request-Capture.md); they need not contain either raw
view.

### One unambiguous repair

Silent correction is allowed only when the rule proves that exactly one
policy-approved output satisfies its output invariants. Zero repairs means pass or
block according to policy. More than one repair means the item is ambiguous and
MUST NOT be silently changed.

### No authority expansion

A correction MUST NOT broaden filesystem access, network access, credentials,
privilege, approval scope, destination host, command class, or sandbox policy.
Repository content cannot enable a correction class that the user, organization,
or system policy has not already authorized.

### Identifier preservation

Provider response IDs, output-item IDs, tool-use IDs, `call_id` values, ordering,
status, and unrelated content MUST be preserved unless a provider profile
explicitly requires a derived identifier. Initial implementations MUST NOT
derive or replace provider identifiers.

### Determinism and idempotence

For fixed rule inputs and a fixed rule version:

```text
correct(input) = output
correct(input) = correct(input)
correct(output) = output
```

Rules MUST NOT depend on wall-clock time, network lookup, ambient locale,
unpinned formatter versions, random values, or mutable global state.

## Architecture

```mermaid
flowchart LR
    provider_response["Provider response bytes"] --> protocol_decoder["Provider protocol decoder"]
    protocol_decoder --> logical_item_buffer["Complete logical item buffer"]
    logical_item_buffer --> correction_engine["Correction engine"]
    correction_engine --> rewrite_ledger["Original/corrected rewrite ledger"]
    correction_engine --> routing_gate["Corrected command-routing gate"]
    routing_gate --> protocol_encoder["Provider-compatible stream encoder"]
    protocol_encoder --> secret_rehydration["Trusted-session secret rehydration"]
    secret_rehydration --> third_party_agent["Third-party agent"]
    third_party_agent --> outbound_shielding["Outbound secret shielding"]
    outbound_shielding --> convergence_check["History convergence check"]
    convergence_check --> provider_request["Next provider request"]
```

### Provider protocol decoder

The decoder turns transport frames into provider-neutral logical items while
retaining enough information for lossless pass-through. It owns:

- content encoding and decompression limits;
- JSON, SSE, HTTP/2 stream, and WebSocket frame parsing;
- response and item lifecycle state;
- delta assembly;
- provider-specific usage extraction;
- exact byte offsets or frame IDs needed for audit correlation.

Unknown event types MUST be preserved and passed through. A decoder may classify
an unknown event as non-transformable, but it MUST NOT discard it.

### Complete logical item buffer

An eligible tool item MUST be fully buffered before any byte belonging to that
item is released downstream. A model may repeat arguments in delta, done,
output-item, and response-completed events. Rewriting only one representation
would create a stream the real provider never could have emitted.

The buffer is item-scoped, not response-scoped. Unrelated text and already
completed items may continue to stream when the provider protocol permits it.
Parallel tool calls have independent buffers keyed by provider item ID and
`call_id`.

Releasing a corrected item commits its correction for the rest of the
response. The proxy keeps the item's rewrite until the response terminates and
applies it to every later representation of the item (an output-item or
response-completed copy). A later copy whose arguments are not the original
ones the correction was made from, or that the profile cannot parse, is a
typed protocol violation: the encoder does not pass it through, the configured
failure policy decides the rest of the stream, and the session's profile is
demoted to observe-only as for a convergence failure. Silent correction is
qualified only on a wire profile whose [experiment matrix](#mandatory-experiment-matrix) shows that later
copies repeat the arguments of the item-done event.

Limits are mandatory:

- maximum logical-item bytes;
- maximum number of simultaneously open items;
- maximum buffering duration;
- maximum JSON nesting and token count;
- maximum correction CPU time and memory.

Exceeding a limit produces a typed decision and follows the configured failure
policy. It never truncates and then corrects an item.

### Correction engine

The engine evaluates the complete provider-neutral item against enabled rules.
It returns one of:

- `unchanged` — valid or outside rule scope;
- `would_correct` — observe mode proposal;
- `corrected` — one or more ordered `silent_safe` corrections applied;
- `ambiguous` — multiple valid repairs or unresolved semantics;
- `invalid_unrepairable` — rule scope matched but no valid repair exists;
- `engine_error` — parser, resource, or internal failure.

### Programmable correction interface

The stable extension boundary is a complete provider-neutral logical item, not
provider wire bytes or token deltas. The core exposes one internal asynchronous
`CorrectionPlugin` interface to built-in and external adapters. A mutating
plugin receives the immutable provider-original item, the current private
candidate revision, prior-stage provenance, and explicitly granted context. It
returns a typed decision; only the core may apply that decision, authorize the
result, update the ledger, register the effective action, and encode
provider-shaped bytes.

The external v1 ABI is a dedicated Active Proxy protocol. It reuses the Extensions
marketplace, signed/content-addressed packages, configuration-backed enablement,
per-part capability grants, per-plugin update policies, pending-update Inbox
reconciliation, and version-negotiation discipline. It does **not** add
response mutation to the frozen, trusted-ish, UI-oriented Plugin Protocol. An
Extension may declare one or more `[[active_proxy_plugins]]` parts, each referencing
a package-relative Active Proxy plugin manifest. Such a part always derives
`affects_sessions = true` and is separately visible in the install grant.
Installing or enabling the Extension does not enable correction: the session must
also opt into an Active Proxy mode and explicitly select that plugin and its
rule IDs.

Active Proxy plugins use the same `ah extensions` CLI, REST service, Marketplace
catalog, signature and content-address verification, enablement resolution,
options, entitlement, revocation, update, removal, and remediation flows as
every other Extension part. There is no Active-Proxy-only installer or plugin store.
Installation validates every part before publishing any of them to a runtime;
an unsupported plugin-part type or invalid Active Proxy manifest rejects the
whole install instead of being ignored or partially installed. Installation
does not execute plugin code or run author-supplied install scripts.

The Extension manifest is the type-routing envelope:

```toml
name = "environment-corrections"
version = "1.0.0"
description = "Correct environment-sensitive tool calls."

[[active_proxy_plugins]]
id = "direnv-enforcer"
manifest = "active-proxy/direnv/active-proxy-plugin.toml"
```

The referenced, deny-unknown-fields part manifest declares the dedicated
protocol range, package-relative platform entrypoints and their digests,
minimum host version, supported item kinds, roles, rule IDs and revisions,
static applicability filters, read/write sets, brokered capability requests,
determinism/idempotence claims, concurrency contract, requested resource
ceilings, and supported platforms. The Marketplace and `ah extensions info` render
these as code-execution and response-mutation grants before installation.
Executable paths, arguments, digests, and maximum capabilities are frozen from
the verified package and trusted policy; Extension options may select only fields
the part manifest explicitly marks configurable.

An Active Proxy part is always **capability-bearing** and session-affecting. The
Extensions/API `privileged` summary therefore reports `true`, but that value
is only an install-time warning and lower-trust enablement clamp; it grants no
authority. The installer records explicit scopes for provider-item inspection,
declared response fields, mutation targets, brokered facilities, and process
execution. The plugin receives only their effective intersection under the
shared [Extensions capability model](Extensions.md#capability-bearing-parts-and-grants).
An explicit `affects_sessions = false` declaration on an Extension containing one
is invalid, not an override. A single Extension may contain UI, agent-native, and
Active Proxy parts; the one enablement record applies to the package, while each
part is routed to its type-specific runtime and grant boundary.

Active Proxy plugins use the same three per-plugin update policies as every
other Extension plugin. Their signed requested envelope includes item kinds,
provider-content read scopes, mutation targets/write sets, brokered executables,
plaintext access, and ambient process facilities, so a change to any of these is
a capability change for `auto-update-only-with-the-same-capabilities`. Under
`auto-update-always`, new requests are still bounded by trusted Active Proxy
policy and host confinement support. A blocked candidate becomes the shared
level-triggered `ExtensionUpdateAvailable` condition; Active Proxy adds no private
updater or notification path. Exact-candidate suppression never changes the
installed session plan, and a newer candidate surfaces again.

Repository configuration may select a preinstalled plugin ID or provide
non-security options. It cannot introduce an executable path, expand plugin
capabilities, grant plaintext access, change `off` to a mutating mode, or weaken
failure policy. Executable identity, package digest, protocol range, and maximum
capabilities come from built-in, owner-local, or administrator-trusted
configuration and are shown by `ah config --explain-security`.

#### Management plane and response data plane

Agent Harbor uses one plugin management plane and one reusable hosting library,
but not one shared execution pipe. `ah-plugin-host` is a Rust library crate,
not a separately deployed process: the unified daemon and every LLM proxy
embed independent `PluginHost` instances with type-specific runtime adapters.
Active Proxy item evaluation MUST NOT be multiplexed through the daemon's host,
through the UI Plugin Protocol, or through a global manager request queue.

The Extensions/plugin manager owns catalog discovery, type-aware manifest
validation, install/enable/update/remove/revoke state, grants, compatibility,
effective-set resolution, and production of an immutable session launch plan.
The launch plan names exact package and executable digests, protocol range,
ordered rules, capabilities, resource ceilings, restart policy, and the session
identity. The foreground proxy's `PluginHost<ActiveProxyRuntime>` consumes that
plan, starts the session-scoped subprocesses, and reports health and audit state
through an injected health sink. The crate itself does not depend on the daemon,
REST service, Inbox, or notification database.

After startup, the foreground proxy communicates over one direct bounded
channel per Active Proxy plugin process. Item bytes and plugin decisions do not
traverse the central plugin manager or daemon-owned host. Consequently a
manager reload, a noisy UI plugin, or traffic for another Active Proxy plugin
cannot occupy the response channel. The session plan and plugin versions are
frozen for the session; install/update reloads affect new sessions, while an
emergency revocation or kill switch cancels the affected lease and atomically
demotes or blocks it according to trusted policy. A version is never hot-swapped
in the middle of an item transaction.

#### V1 subprocess model

The proxy embeds one in-process `ah_plugin_host::PluginHost` and external
plugins run as its long-lived supervised children, one OS process per enabled
plugin per agent session. `PluginHost` is an abstraction and supervisor, not an
additional service process. The current `raw-tls-mitm-launch` production path
starts one foreground proxy for an agent session and stops it when the child
agent exits, so the host and its plugin children are session-scoped today. A
pooled or shared proxy is a separate future topology decision. Even then, a
plugin process may be shared only after proving tenant, session, failure, and
secret isolation; V1 deliberately chooses the simpler boundary.

The host starts and handshakes enabled processes while the session is being
prepared. Process startup is therefore not on the first eligible response's
critical path. A warm process handles multiple items until session end, idle
expiry, crash-budget exhaustion, or configuration revision. The response path
performs one RPC per completed mutable item per ordered plugin stage; it MUST NOT
perform RPC for each SSE event, WebSocket frame, or argument delta. Unrelated
text remains streamable while a tool item is buffered.

Each plugin has independent stdin, stdout, stderr, request correlation, queue,
deadline, restart budget, circuit breaker, and process resource limits. The
foreground proxy first applies signed static applicability filters, so it does
not enqueue an item to a plugin that cannot own any target on that item. A full
or flooded channel trips only that plugin's limit; it cannot backpressure a
different plugin's channel or a different session.

The host restarts a crashed child with bounded exponential backoff and jitter.
A transient crash is recorded in the audit/metrics stream but does not create a
user task by itself. When failures exceed the configured threshold within the
crash window, or the restart budget is exhausted, the host opens only that
plugin's circuit and emits a typed persistent crash-loop transition through its
health sink. Recovery requires a configured stable-running interval; merely
spawning a replacement child does not clear the condition.

The proxy submits this transition to Notification Routing A.9's typed
PluginHost health source. A.9 alone maps it to the level-triggered
`PluginCrashLoop` item using a stable correlation key over owner role, proxy
instance/session scope, installed plugin identity, and part ID. The generation
identifies the installed version and executable digest plus the crash episode
and restart-policy revision. Repeated failures update one Inbox row in place;
stable recovery, disablement, removal, successful update, revocation, or
intentional proxy/session teardown clears it. The item is attention-required
and offers bounded-log inspection, restart,
disable, and update actions when authorized, but never embeds provider content,
prompts, tool arguments, secrets, or unbounded stderr. A faulty child cannot
delay another child's I/O or notification delivery.

Composition still has an unavoidable semantic cost: ordered mutator B cannot
evaluate the candidate until mutator A has produced it. A slow required mutator
therefore delays that item up to its individual stage deadline. This is bounded,
accounted separately per stage, and contained by an overall item deadline. On a
deadline breach the transaction follows atomic rollback/block policy and opens
the offending plugin's circuit breaker, preventing repeated timeout payment.
Unrelated item/plugin pairs, original/final observers, and final validators run
concurrently when their declared dependencies permit. No implementation may
claim to remove latency by releasing an intermediate candidate or bypassing a
required mutator silently.

The wire protocol is JSON-RPC 2.0-style request/response messaging over stdin
and stdout, framed as one compact JSON object per line. JSON-RPC itself is
[transport agnostic](https://www.jsonrpc.org/specification); NDJSON matches the
existing browser-backend and plugin-child transports in this repository. Stdout
is protocol-only, stderr is bounded diagnostic output, and every direction has
maximum line, nesting, queue, and in-flight-request limits. V1 methods are:

- `initialize` — negotiate protocol version, plugin identity, correction
  capabilities, item kinds, rule revisions, determinism declaration, and
  resource limits;
- `item/evaluate` — evaluate one immutable original/current-candidate pair at a
  named pipeline stage and return a typed decision and optional replacement
  fields;
- `item/cancel` — best-effort cancellation notification for a disconnected or
  cancelled provider response;
- `shutdown` — bounded graceful teardown before forced process-tree cleanup.

Every `item/evaluate` request carries the original digest, current candidate
revision and digest, pipeline revision, stage ordinal, and already-applied rule
revisions. The result is one of `unchanged`, `proposal`, `block`, `ambiguous`,
`invalid_unrepairable`, or `plugin_error`. A proposal contains typed replacement
fields for the item kind, not arbitrary provider-native events or a general JSON
Patch. The host rejects a stale digest, undeclared rule, write outside the
manifest write set, forbidden field change, identifier mutation, invalid
output, authority expansion, or oversized result. No plugin-provided bytes are
released until the whole item transaction commits.

#### Capability and failure boundary

A process boundary contains crashes but does not make code trustworthy. Every
plugin process runs through Agent Harbor's sandbox with a constructed
environment, no inherited provider credentials, and no filesystem, network,
or child-process access by default. The host supplies no clock or randomness.
Because not every supported OS can hermetically deny native clock/random
syscalls, an arbitrary native plugin is not automatically eligible for
`silent_safe`: it also needs a trusted signer or owner registration and
determinism conformance evidence. A rule may receive only the shielded logical
item, the relevant declared tool schema, provider/client profile identifiers,
and host-computed project evidence. Raw authorization headers, hidden reasoning,
unrelated conversation content, and the placeholder-to-secret map are never
plugin inputs.

Additional facilities require an install-time and session-time capability grant,
for example read-only access to one pinned grammar catalog or execution of one
digest-pinned formatter. The host owns those facilities and can broker them
instead of widening ambient process access. Repository content cannot grant a
capability.

Plugin timeout, crash, malformed output, protocol mismatch, or restart-budget
exhaustion becomes `engine_error` and follows the selected rule's failure
policy. The default `correct` policy rolls back the entire item transaction and
forwards the immutable provider-original item; it never commits earlier stages
from a failed chain. A strict `block` policy is valid only for an explicitly
enumerated enforcement scope. The host never switches from a failed plugin to
an unversioned fallback implementation inside the same correction decision.

#### Scripting and portable runtimes

No general scripting engine is embedded in the proxy for v1. The subprocess ABI
already permits Python, JavaScript, Lua, Rust, or any other language, and avoids
making a language runtime part of the proxy's memory-safety boundary. Friendly
authoring runtimes may later be ordinary adapters to the same protocol:

| Runtime                | Strength for this use                                                                                                                                                  | Reason not to make it the v1 host ABI                                                                                                                                                                                                      |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Python                 | Familiar to automation authors, broad parsing/formatting ecosystem, and officially supported as an [embedded extension language](https://docs.python.org/3/extending/) | Interpreter distribution, dependency isolation, startup, memory, and native-extension authority must be solved; the subprocess ABI already supports Python without committing the proxy to CPython                                         |
| JavaScript             | Familiar to agent-tool and Web developers; Node-compatible subprocesses are immediately usable and [QuickJS](https://bellard.org/quickjs/) is a small embedded option  | Node-class runtimes have material startup/memory costs, while a smaller engine creates a separate compatibility, module, and sandbox surface                                                                                               |
| Lua                    | Intentionally [lightweight and embeddable](https://www.lua.org/manual/5.4/), with a small host API                                                                     | Library availability, packaging, typing/tooling, and removal of unsafe standard libraries need a product-quality bridge                                                                                                                    |
| WebAssembly components | Language-neutral typed interfaces, compiled-artifact reuse, and host-controlled capabilities                                                                           | The component model is enabled in Wasmtime but is [not yet a phase-4 standard](https://docs.wasmtime.dev/stability-wasm-proposals.html); component toolchains and WASI capability design add complexity before the item contract is proven |

No one of these runtimes is selected by this specification. The direnv and
formatter pilots first run through the any-language subprocess ABI. Cold/warm
latency, memory per session, process count, packaging friction, sandbox gaps,
and author experience determine whether a Python, JavaScript, Lua, or Wasm
adapter campaign is justified. Any adapter implements the same canonical
item/decision contract and cannot introduce a second correction API.

The accepted M0 decision, alternatives, threat boundary, and reopening criteria
are recorded in
[Active Proxy Subprocess ABI ADR](Active-Proxy-Subprocess-ADR.md). Its
machine-checkable counterpart and platform-tagged measurement harness live in
`crates/ah-active-proxy-bench`. That crate is measurement infrastructure, not a
preview of the M2 logical-item model, M4 protocol, or X10 PluginHost supervisor.

#### M0 cost budgets

The off path is the pre-feature response path: it starts no correction process,
builds no logical-item buffer, and performs no transform-specific allocation.
Later implementation milestones must demonstrate that invariant directly; a
microbenchmark cannot substitute for the byte/path comparison.

Cold process spawn and handshake are measured and reported separately because
they occur during session preparation, outside the response critical path. For
one prewarmed no-op plugin and one completed 64-KiB item, the release budget is
at most **5 ms p95 and 20 ms p99** on the supported reference platform set:
Linux x86-64, macOS arm64, and Windows x86-64. A report is meaningful only when
it records the platform identity, percentile distribution, repetition count,
payload size, chain depth or concurrency where applicable, and a semantic
outcome for timeout, cancellation, and crash/restart. Network latency is not
included and must not be used to excuse a missed local IPC budget.

The cost harness measures cold spawn plus handshake; warm no-op RPC and JSON
encode/decode at 1, 4, 16, 64, and 1024 KiB; ordered plugin chains; concurrent
sessions; timeout enforcement; cancellation; and crash/restart. A developer
baseline can be produced after building both package binaries:

```text
active-proxy-cost-bench --output <new-evidence-file.json>
```

The output path is create-only so a later run cannot silently replace retained
evidence. Exploratory reports under `target/active-proxy-bench/` are disposable
developer artifacts and MUST NOT be cited as milestone-completion evidence.
Completion evidence is generated directly into the create-only canonical path
`specs/evidence/active-proxy/<milestone>/`, committed with the implementation it
measures, and cited with its SHA-256 digest, plan, lifecycle deadlines, platform
identity, and relevant distribution. A refresh creates a new file; it never
overwrites or silently reclassifies an older measurement.

The current M0 developer baseline is the checked-in
[final-review native Windows x86-64 report](evidence/active-proxy/m0/windows-x86_64-native-2026-08-27-final-review.json),
SHA-256
`919278e6c01e9cf67d23ed787bb1db6c1855fbfff796fe0d9939cac2162304fa`.
Its create-only baseline plan records 20 samples per normal dimension, exact
1/4/16/64/1024-KiB payloads, chain depths 1/2/4/8, concurrency 1/4/16, and
independent 10,000-ms fixture RPC and process deadlines. The 64-KiB warm no-op
distribution is 1.034 ms p50, 1.090 ms p95, and 1.108 ms p99 after rounding to
three decimals. This is reproducible developer evidence for the M0 cost model,
not cross-platform release qualification.

M0 pins the budget, report schema, retention rule, and one post-fix developer
baseline. M14 owns statistically bounded cross-platform release qualification
against the production PluginHost path. Historical pre-fix measurements remain
useful diagnostic evidence but cannot be substituted for either the current M0
baseline or M14's production-path matrix.

Each implementation milestone is also mutation-tested during independent
review. The mutation scope includes every executable and library path changed
by that milestone. Surviving, timed-out, nonviable, and excluded mutants are
reviewed individually; acceptance requires every viable in-scope semantic
mutant to be detected by a non-ignored automated regression. The run retains a
unique complete-output log and the milestone notes record exact scope and
outcome counts. Ordinary green tests alone are not completion evidence.

### Provider protocol encoder

The encoder emits a coherent provider-shaped downstream sequence. It MUST:

- regenerate every repeated representation of changed arguments;
- preserve provider event ordering and terminal events;
- preserve IDs, `call_id`, item type, and status;
- preserve unrelated fields byte-for-byte when feasible and semantically when
  byte preservation is impossible;
- leave provider-reported usage authoritative and unmodified;
- never claim that corrected downstream text changed provider billing.

For an unchanged item, a byte-for-byte fast path is preferred.

### Request convergence checker

After outbound secret shielding, the checker compares the next model-visible
history with the corrected, shielded ledger entry. Comparison is semantic and
provider-aware, with canonicalization limited to serialization differences that
the provider profile proves irrelevant.

A missing corrected item, an original item replayed in its place, a mismatched
tool result, or a changed `call_id` produces an `ActiveProxyConvergenceFailed`
event. The profile is demoted to observe-only for that session before any further
silent corrections.

## Correction-rule contract

Each rule has a signed or built-in manifest containing at least:

```text
rule_id
rule_version
role
input_item_types
provider_constraints
client_constraints
matcher
validator
transformer
output_validator
read_set
write_set
composes_after
risk_class
resource_limits
required_project_evidence
required_executables_and_versions
fallback_policy
```

The manifest and all grammar/formatter inputs are hashed into a
`correction_revision`. The revision is recorded with every decision.

### Rule composition

Composition is an item-scoped transaction with four roles:

1. `observe_original` plugins may inspect the immutable provider-original item
   in parallel. They may report findings or `would_correct`, but cannot mutate,
   approve, deny, or sit on the commit critical path. A result that misses its
   advisory deadline is discarded or recorded late without delaying release.
2. `mutate` plugins run as a strictly sequential, feed-forward pipeline. Each
   receives both the immutable original and the current private candidate. It
   returns `unchanged`, one typed proposal, `block`, or a typed failure.
3. `validate_final` plugins inspect the fully composed candidate, may run in
   parallel, and return only `allow`, `block`, or a typed failure. Any valid
   block wins; validators cannot repair the candidate they reject.
4. `observe_final` plugins receive the committed original/corrected digests and
   provenance asynchronously. They cannot change the decision.

Only mutators are ordered. The effective configuration MUST name every mutator
in one total pipeline order; package discovery, process start, response arrival,
hash-map iteration, and plugin ID are never mutation-order tie-breakers. Managed
policy may require a mutator and constrain its position. A lower-authority layer
cannot move another mutator across that boundary or remove its validation.

Every rule declares typed read and write sets. A proposal outside its write set
is invalid. Two rules whose write sets overlap are rejected at configuration
compile time unless both manifests name the pairwise relationship, the later
rule declares `composes_after` the earlier rule, and their package includes
compatibility fixtures for that order. Disjoint mutators still run in the total
order in v1; parallel proposal/merge is a possible optimization only after an
equivalent-result proof. Two formatters claiming the same content target are
therefore a configuration conflict by default, even if they often produce the
same bytes.

The host applies each valid proposal to a new private candidate revision,
revalidates the changed fields, and passes that revision to the next mutator. It
does not rerun an earlier plugin, seek a fixed point, or recursively trigger the
pipeline on plugin output. Each mutator runs at most once per item and must be
independently deterministic and idempotent. A long-lived process may cache
immutable catalogs, but a correction decision cannot depend on the order in
which other items were evaluated.

The transaction commits once, after all mutators, participating output
validators, provider schema checks, and host authority checks accept the same
candidate. A timeout, crash, stale precondition, invalid proposal, validator
failure, cancellation, or policy rejection follows the transaction failure
policy: `passthrough` rolls back every private candidate and releases the
provider-original item, while `block` releases no partial item. An explicit
validator block is terminal. Audit records retain every stage and digest even
when the transaction rolls back.

Parallel tool items use independent transactions. No plugin may mutate another
open item, and commit order cannot change either result.

### Lessons from agent-native hooks

Current agent hook systems validate the subprocess shape, but they also show why
Active Proxy needs a stricter composition contract:

| Agent hook system                                                                                 | Documented behavior                                                                                                                                                       | Active Proxy lesson                                                                                                                                           |
| ------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| [Codex hooks](https://learn.chatgpt.com/docs/hooks)                                               | Matching command hooks for an event launch concurrently; `PreToolUse` can replace supported tool input, but hosted and specialized paths are not all covered              | Parallelism is suitable for immutable observers, not feed-forward mutators; native hooks are a guardrail rather than the correction enforcement boundary      |
| [Claude Code hooks](https://code.claude.com/docs/en/hooks)                                        | All matching hooks run in parallel; `PreToolUse` replaces the whole input and defines `deny > defer > ask > allow`; `CwdChanged` can maintain a session environment       | Decision precedence and mutation order are separate algebras; lifecycle hooks may complement environment setup without becoming a second command rewriter     |
| [Gemini CLI hooks](https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/reference.md) | Hook groups choose sequential or parallel execution; `BeforeTool` merges argument overrides; `BeforeToolSelection` explicitly unions allowlists and makes `NONE` dominant | Every field that accepts multiple contributions needs an explicit merge rule; merely running hooks sequentially does not specify feed-forward input semantics |
| [Cursor hooks](https://prod.cursor.com/docs/hooks)                                                | All matching configuration sources run; conflicting responses merge by Enterprise, Team, Project, then User priority; `preToolUse` may replace input                      | Configuration authority is useful for policy floors, but source priority must not silently choose between semantic rewrites of the same target                |

The external Active Proxy protocol intentionally resembles the JSON-over-stdio
hook pattern, but an agent-native hook fires after the provider response has
already crossed the proxy boundary. It cannot by itself prove that the
agent-visible response, actual action, and next provider request share one
worldview.

For each qualified client profile, the proxy records which native hook surfaces
are present and chooses one owner for each mutation target. When Active Proxy
owns a command or file-content target, an equivalent native mutating hook MUST
be disabled, placed in audit-only mode, or proven absent. If the client can
silently apply a later rewrite and the proxy cannot observe the effective tool
input, that profile remains observe-only. The action gate compares the effective
input and result with the committed ledger and demotes correction on any
mismatch.

Native hooks remain useful for observation, approval, lifecycle setup, and
explicit post-execution cleanup. A native `CwdChanged` hook may maintain a
Claude Code session environment instead of the direnv command wrapper for that
profile, but both mechanisms cannot own the same command. Likewise, a native
post-write formatter is a recorded side effect, not evidence that the provider
originally emitted the formatted bytes.

### Risk classes

| Risk class          | Meaning                                                         | Permitted mode                                      |
| ------------------- | --------------------------------------------------------------- | --------------------------------------------------- |
| `observe_only`      | Useful detector without a proof of unique semantic preservation | Observe only                                        |
| `silent_safe`       | Unique, deterministic, authority-preserving correction          | Correct or enforce                                  |
| `approval_required` | Deterministic but intentionally changes project behavior        | Never silent; requires an existing approval channel |
| `forbidden`         | Broadens authority or cannot preserve meaning                   | Reject rule at load time                            |

No probabilistic classifier, including another LLM, can promote a proposal to
`silent_safe`. A classifier may route an item to visible review.

## Initial correction families

### Structured tool-argument correction (follow-on)

The engine validates completed arguments against the exact tool schema captured
for that request. JSON Schema defines validity; it does not authorize coercion.
Any conversion therefore also requires a trusted rule manifest that names the
exact tool, field path, source representation, and target representation.
Initial silent-safe operations are intentionally narrow:

- canonical JSON serialization;
- a string-to-number or string-to-boolean conversion only when an exact-field
  rule authorizes it, the schema allows exactly one target type, and the lexical
  form has one canonical interpretation;
- removal of a duplicate object key only when all duplicate values are
  semantically identical;
- canonical enum spelling only when the tool-specific rule authorizes that
  normalization and it maps to exactly one enum member.

The engine MUST NOT invent missing required values, drop unknown keys unless the
tool contract explicitly defines them as ignorable, reorder positional
arguments, or choose among union branches using a heuristic.

Provider-native strict structured output remains preferable. Active correction
is a compatibility layer for client/provider combinations where invalid output
still reaches the agent.

### CLI grammar correction (follow-on)

CLI correction consumes a versioned grammar for the exact executable version.
The grammar source may be built into Agent Harbor or supplied by an approved,
content-addressed catalog. The
[Reprobuild project](https://github.com/metacraft-labs/reprobuild) is a candidate
source because its typed tool definitions are intended to make misspelled
options and type mismatches fail at compile time.

The correction path is:

1. parse the tool's structured command field into a shell AST or an argument
   vector, according to the agent tool contract;
2. identify the executable without executing shell expansion;
3. select the grammar by executable identity and verified version;
4. parse CLI arguments and produce zero, one, or many repairs;
5. accept only one repair that preserves command target, operand values,
   redirection structure, pipeline structure, working directory, and environment;
6. render using the same shell/argv contract and parse it again;
7. require AST equivalence except for the explicitly corrected grammar node.

String concatenation is not an acceptable command transformer. Shells, quoting,
Windows command-line parsing, PowerShell, and direct argv tools require distinct
parsers and renderers.

An edit-distance or nearest-name suggestion is not `silent_safe`, even when it
has one closest result. Silent correction requires an explicit, versioned alias,
deprecated-spelling, or canonicalization mapping in the trusted grammar. A
grammar may still report other suggestions in observe mode.

### Pilot 1: direnv command enforcement

The first correcting plugin enforces an explicitly approved direnv environment
for eligible command tool calls. It is a separate rule from CLI typo correction
and may apply only when all of the following hold:

- trusted policy enables the plugin and selects `direnv` for this project;
- the host determines one project root from the workspace and working directory;
- the `.envrc` has already passed direnv's independent allow mechanism;
- the `direnv` executable version and digest are verified;
- the original command is not already inside the environment;
- the transformation preserves argv boundaries, working directory, signals,
  exit status, and standard streams;
- the environment delta is exactly the already allowed, digest-bound direnv
  configuration and cannot weaken sandbox, egress, or approval policy.

The documented form is
[`direnv exec DIR COMMAND [...ARGS]`](https://direnv.net/man/direnv.1.html).
The plugin transforms a host-provided typed command, not a raw string. The
initial silent-safe scope is either direct argv execution or a shell AST that
contains exactly one simple command and no pipelines, redirections,
substitutions, shell functions, compound statements, or leading environment
assignments. The output is reparsed and must equal the original command AST
after removal of the one expected wrapper node. Compound shell programs remain
unchanged; blindly prepending text is forbidden.

The host, rather than the plugin, supplies project-root, direnv-authorization,
executable, version, and already-active evidence. A repository's mere presence
of `.envrc` is applicability evidence, not authority to enable the rule or allow
that file. An already wrapped command is unchanged. A different wrapper,
ambiguous project root, denied or changed `.envrc`, or incompatible native
environment hook makes the item ineligible or explicitly blocked according to
policy.

`repro exec -- [cmd]` is a follow-on environment adapter behind the same typed
target and ownership rules; it is not part of the first pilot.

### Pilot 2: pre-write code formatting

The second correcting plugin formats code only when the complete file bytes are
a typed argument of a recognized whole-file write tool and the transformation
occurs before that tool is released. The first pilot excludes patches, partial
writes, binary content, generated content embedded in shell commands, and files
whose language or formatter selection is ambiguous. The formatter executable,
version, configuration, and input mode must be pinned, deterministic, bounded,
and selected by trusted policy plus host-computed path evidence. The corrected
content delivered to the agent must be exactly the content written to disk.

The formatter plugin owns only the content field. It cannot change the path,
write mode, permissions, encoding declaration, tool identifiers, or unrelated
arguments. One formatter has an exclusive lease on a content target by default.
An explicit formatter chain needs pairwise order declarations, compatibility
fixtures, and idempotence of the entire chain; install or discovery order is not
sufficient.

Running a formatter or linter after an opaque shell command has already written
a file is not transparent response correction. That is an execution
intervention and requires its own recorded tool/action boundary. Active Proxy
may coordinate with such a subsystem, but MUST NOT pretend the model emitted
bytes it never delivered to the agent's write tool.

## Continuation modes

### Full-history replay

This is the preferred mode. The client sends prior assistant and tool items in
the next request. The convergence checker verifies that the agent replayed the
corrected item. The provider then sees the corrected branch and can cache it
under its normal prefix rules.

### Mixed full history and response identifiers

Some clients send full model-visible history while also using a short-lived
provider response identifier for bootstrap or reasoning state. A profile may
support this only after capture proves which source is authoritative for each
item and a correction experiment proves that the provider receives the changed
history.

### Provider-stateful opaque continuation

If a client sends only `previous_response_id`, `previous_interaction_id`, a
conversation handle, or another opaque reference plus new input, the provider
can reconstruct the provider-original response. Rewriting downstream bytes does
not mutate that stored object.

Transparent correction is disabled by default for this mode. A provider adapter
may later qualify exactly one of these visible strategies:

- append a compact correction item to the new input;
- reconstruct a complete stateless history, including required reasoning or
  encrypted items;
- retain provider-original history and append an effective-action record that
  explains what actually ran.

Each strategy changes the model-visible conversation and must be tested for
cache, semantics, billing, and identifier correctness. Generic stateless
reconstruction is forbidden.

## Prompt-cache preservation and economics

### Cache-affecting fields

The request path MUST preserve, unless a correction strategy explicitly requires
otherwise:

- provider cache-affinity keys;
- model and reasoning settings;
- tools, tool ordering, and tool schemas;
- structured-output schemas;
- cache-control options and breakpoints;
- stable instruction and environment ordering;
- organization, project, workspace, or location routing dimensions exposed by
  the provider.

A time-travel branch or side conversation may have a new Agent Harbor branch ID
without receiving a new provider cache key. Cache-key lineage is a provider
adapter decision backed by rate-limit and isolation evidence, not a consequence
of the application branch ID.

Cache-affinity keys MUST NOT alone identify a logical thread or branch in the
rewrite ledger, live tool catalogs, or convergence checks. Preserve those keys
while binding branch-local state to qualified client/transport identity within
the authenticated owner's scope. When that identity is ambiguous, remain
observe-only rather than guessing a branch. Interleaved branches sharing a cache
key MUST NOT consume one another's rewrites or results, or demote one another
for a branch-local convergence failure. Inherited prefixes remain immutable and
retain their originating identity. A mocked-provider routing trace establishes
none of the provider's KV-cache retention, storage, or hit behavior.

### Localized fork cost

Let:

- `D` be tokens from the first correction point to the old longest reusable
  breakpoint;
- `R` be the provider's cached-read price multiplier;
- `W` be the provider's cache-write price multiplier.

If the unchanged branch would have read those tokens and the first corrected
request writes them, the maximum incremental input cost is approximately:

```text
(W - R) * D
```

For the documented OpenAI GPT-5.6 and Anthropic five-minute rates, this is
`1.15 * D` uncached-input-token equivalents. This cost is normally paid once per
retained corrected prefix, not on every later turn. The formula is an upper-bound
planning model; provider usage fields are authoritative.

### Benefit decision

The proxy records, per provider profile and correction rule:

- corrected and unchanged counts;
- convergence failures;
- cache reads, writes, and uncached input;
- correction-point rollback size when observable;
- avoided repair turns, estimated only from controlled A/B evaluation;
- input, output, latency, and monetary deltas;
- false-correction and task-success deltas.

Production enablement requires an evaluation showing no correctness regression
and a positive expected benefit after cache cost. A short context is not padded
merely to qualify for provider caching.

## Tool execution and command routing

The Active Proxy runs before the response gate in
[Proxy-Driven Command Routing](Proxy-Driven-Command-Routing.md). The ordering is
normative:

1. receive and capture the provider-original item;
2. buffer and validate the complete item;
3. produce the corrected item, if any;
4. insert the **corrected effective command** into the command-routing allowlist;
5. await the allowlist acknowledgement;
6. serialize the corrected item downstream;
7. observe the matching execution and bind it to the correction ledger;
8. verify the tool result and next provider request.

Registering the original command would violate worldview convergence and could
route the wrong operation. Releasing a partial tool call before registration
would violate the existing happens-before guarantee.

If the agent does not execute a corrected item, the pending allowlist entry
expires normally and the correction ledger records `not_executed`. If the agent
executes a different command, the allowlist must not match it and the proxy emits
a convergence failure.

## Security and trust model

### Transformation ordering with secret shielding

The response path is:

```text
provider-original shielded bytes
→ protocol decode
→ Active Proxy correction on placeholders
→ corrected allowlist registration
→ protocol encode
→ trusted-session rehydration, if permitted
→ agent
```

The request path is:

```text
agent history
→ outbound secret shielding
→ Active Proxy convergence check on placeholders
→ provider
```

Correction rules never need plaintext secrets. Trusted capture stores the
provider-original and corrected **shielded** representations by default.
`third_party_no_store` sessions retain the structural prohibition on
rehydration described by [Outbound Secret Shielding](Outbound-Secret-Shielding.md).

### Grammar and formatter provenance

- Built-in rules are reviewed and shipped with Agent Harbor.
- External catalogs are content-addressed, signature-verifiable, and pinned to a
  catalog revision.
- Repository files may select among already authorized rules but cannot install
  executable proxy code.
- Grammar ingestion is data parsing, not module loading, macro expansion, or
  code execution.
- Formatter binaries run in a restricted helper process with time, memory,
  filesystem, and network limits. Prefer pure library implementations.
- Tool and executable versions must match the rule's declared range. Unknown
  versions demote the rule to observe-only.

### Forbidden silent transformations

Silent rules MUST NOT:

- add `sudo`, privilege flags, approval bypasses, or sandbox escapes;
- change executable, subcommand, operand, path, host, URL, or credential;
- add a pipeline, redirection, command substitution, glob, or shell expansion;
- remove a safety, dry-run, confirmation, or read-only flag;
- convert a read operation into a write or a local operation into a network one;
- repair destructive commands;
- reinterpret opaque binary, audio, image, or encrypted content;
- invoke an LLM to choose the replacement.

Environment wrapping is permitted only under its explicit rule because the
wrapper is the intended project execution boundary, not an arbitrary executable
change.

## Audit and observability

Every evaluated item emits one `ActiveProxyDecision` with:

- session and provider-profile revision;
- provider request/response and logical-item identifiers;
- `call_id` or provider equivalent;
- rule ID, version, and correction revision;
- decision and stable reason code;
- provider-original and agent-delivered keyed digests;
- shielded byte lengths and correction latency;
- effective-action correlation ID;
- capture references allowed by the session's storage policy.

Raw content is not duplicated into general event metadata. Operator-visible
digests use a deployment-keyed construction so they cannot become a dictionary
oracle for sensitive content.

Cache accounting is emitted separately as `ActiveProxyCacheObservation` after
the provider reports usage. It contains the provider's numeric fields verbatim,
their provider-specific names, a normalized read/write/uncached view when
possible, and a keyed cache-lineage identifier. It never records a raw
user-derived cache key.

The trusted local rewrite ledger binds:

- provider-original shielded item;
- corrected shielded item;
- agent-delivered representation;
- rule revision;
- effective action and result;
- next-request convergence outcome;
- provider usage and cache observations.

Audit retention, encryption, export, and redaction follow
[LLM Request Capture](LLM-Request-Capture.md) and
[AHR Event Fusion](AHR-Event-Fusion.md).

### Synthesized turns

A turn the proxy answers itself has no provider-original item, and its audit
record says so rather than leaving the field absent. The one such turn today is
the first-response `ah agent notifications` bootstrap
([Agent-Notification-Channel.md](Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap)).
It is recorded **before** delivery, in an append-only JSONL ledger, as an
`agent-harbor.synthesized-turn.v1` record carrying:

- `origin: agent_harbor_synthesized` and `provider_original: null`;
- the session, agent, agent version, requesting `User-Agent`, wire format and
  streaming flag;
- the synthetic message id and tool-use id, the tool and its input;
- the exact delivered bytes and their SHA-256.

A separate record marks the first time the agent's next request carried the
turn's result, and the proxy folded it into the request sent upstream. That
record is the next-request convergence outcome. A turn the ledger cannot record
is not delivered. The response carries `x-agent-harbor-synthesized`, and no
synthesized turn is reported as provider output, as an LLM API call, or as model
tool use. The ledger holds only what Agent Harbor wrote, never request content,
so it is kept under every session trust class. (☐ Planned: under a
`third_party_no_store` grant, an [injected note](#injected-notes) is recorded without its bytes.)

### Journal-feed turns (Manager proxy-fed baseline)

_Serves: [`FM-AREQ32`](Manager-Agent.md#fm-areq32-the-proxy-holds-a-manager-sessions-journal-feed-and-forwards-only-its-forks-real-turns), [`FM-AREQ36`](Manager-Agent.md#fm-areq36-claude-codes-manager-sessions-are-made-by-the-proxy-fed-baseline)._

◐ Production requirement for Claude Code (operator decision 2026-11-14,
`FM-AREQ36`); the other agents' rows stay under evaluation in
[Manager Agent → How a Manager Session Is Made](Manager-Agent.md#how-a-manager-session-is-made-candidates-under-evaluation).
A Manager **baseline** session is fed each Manager Journal entry as a turn, and
the proxy answers that turn itself with one fixed reply, without calling the
provider. The baseline's conversation is thereby the journal and fixed replies
only, and its forks, whose requests the proxy forwards, all carry that prefix.
The stage runs wherever the session's provider traffic is intercepted
([Unified-Capture-Path.md, UCP-AREQ1](Unified-Capture-Path.md#ucp-areq1-local-and-remote-mode-capture-an-agents-provider-traffic-the-same-way)):
in local mode in the per-launch MITM (`raw-tls-mitm-launch`); in fleet mode,
where that wrapper is a pure relay, in the fleet proxy's interception of the
session's capture session. Either way it runs after secret shielding, so a
warm call carries what a forwarded request would.

- **Enabling.** The stage is off unless the launcher hands the session's
  interception a feed spec (`ah_domain_types::manager_feed::ManagerFeedSpec`).
  The proxy accepts one on both paths below, and the launcher sets it from
  `ah <agent> --manager-feed <json>` (Claude Code only), which the Manager
  host's executor renders from a launch's `managerFeed` setting. A launch that
  names one and would run without the stage (no capture proxy, an agent other
  than Claude Code, a devcontainer or VM, a server) is refused before the
  agent starts. Shown in local mode with the real Claude Code, through
  `ah claude` against the scenario mock
  (`tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`,
  `e2e_claude_code_manager_feed_through_ah_claude_keeps_the_fed_prefix`,
  `e2e_claude_code_fork_reproduces_the_warmed_feed_request_through_ah_claude`,
  `e2e_ah_refuses_a_manager_feed_launch_without_its_feed_stage`); ☐ not yet
  shown end to end in fleet mode. In local mode the spec is the wrapper
  option `--manager-feed <json>`, next to
  `--monitor-bootstrap`; in fleet mode it is the capture-session request's
  `manager_feed` field, and the fleet proxy ignores the spec's `state_dir`, a
  path on the device, keeping the records in its own state directory
  (`manager-feed/`, one subdirectory per device) and the ledger in the capture
  session's directory. The capture session keeps the spec, so a session the
  fleet proxy reloads after a restart keeps its stage. The Manager host asks
  for one per launch: the baseline's launch names its role `baseline` and the
  conversation it starts (Claude Code's `--session-id <uuid>`, which the host
  chooses); a fork's launch names role `fork` and the baseline it forks. In
  local mode both name the same `state_dir`, where the stage keeps one small
  record per baseline (below); in fleet mode the fleet proxy prunes a record
  not written for 24 hours, like its conversation records. Unlike the
  bootstrap, a spec that does not
  parse or validate fails the launch (the wrapper exits with an error; the
  fleet proxy refuses the capture session as an invalid request naming
  `manager_feed`): a baseline running without its stage would forward its
  feed turns to the model.
- **What is answered.** A request is a feed turn, and is answered, only when
  all of these hold: the session was launched with role `baseline`; it is an
  Anthropic Messages inference request (`POST …/v1/messages`; token counting
  and every other endpoint are forwarded); its `X-Claude-Code-Session-Id`
  names the spec's baseline conversation; and it carries no
  `X-Claude-Code-Agent-Id`, which marks a sub-agent's request (its presence
  decides, whatever its value, including a value that is not UTF-8). The
  endpoint is judged on the URL the provider would be sent, its dot segments
  resolved, so `/v1/messages/.` is a Messages request. The request's
  content is never read to decide it. A feed turn is never forwarded to be
  answered by the model: one whose body cannot be decoded or parsed is
  refused with `400` (the same bytes would fail again, and Claude Code does
  not retry a `4xx`), and one the ledger cannot record is refused with `500`.
  A fork is a launch of its own, with role
  `fork`, and its requests name the fork's own new session id, so whatever a
  fork sends is forwarded even though its history holds the baseline's feed
  turns. Every request of the baseline session that is not on that endpoint,
  or names another conversation, is forwarded as usual.
- **How entries arrive.** The Manager host delivers each entry to the
  baseline as a user turn: as a prompt to the resumed baseline, or as an
  `ah agent notifications` notification where the baseline runs Claude Code's
  `Monitor` stream tool (2.1.140–2.1.332), started by the first-response
  monitor bootstrap
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap)).
  Either way the turn the agent sends is answered by the rule above; the
  proxy does not need to know which.
- **The reply takes no action.** It is fixed bytes per wire format: the
  assistant text `Noted.`, no tool use and no thinking, with zero usage and a
  message id starting `msg_agentharbor_feed_`. It is not empty, because some
  agents reject an empty model response. The response carries
  `x-agent-harbor-synthesized: manager-feed`, and each answered turn is one
  record in the session's synthesized-turn ledger
  (`<out-dir>/synthesized-turns.jsonl`; in fleet mode the capture session's
  directory) with `origin: agent_harbor_synthesized`, the baseline's
  conversation id, the turn's block count and the warm-up taken or skipped,
  never a credential or a body.
- **The seed script (the seeded start).** ◐ The design is approved by the
  operator, 2026-11-24 ([`FM-AREQ36`](Manager-Agent.md#fm-areq36-claude-codes-manager-sessions-are-made-by-the-proxy-fed-baseline),
  "The seeded start"): the proxy answers the baseline with scripted turns
  whose tool calls the agent executes, then hands off, and only forks are
  forwarded. The rules below: _Approved 2026-12-04 by ZK (FM20 seed-script rules)._
  A baseline's spec may carry a seed script
  (`ManagerFeedSpec.seed`, the format `ah_domain_types::manager_seed::SeedScript`,
  defined with the launcher: [Manager Agent → The seed script](Manager-Agent.md#the-seed-script)).
  Only role `baseline` carries one; a spec with one on another role, one that
  does not validate, or one over 64 KiB serialized (it travels as a
  command-line argument) fails the launch. Its feed turns, chosen by the rule
  above, are then answered as follows, the step read from the request and
  never from a counter, so a retried request gets the answer it got before
  (`llm_api_proxy::manager_seed`):
  - a turn whose last message answers step _k_'s calls gets step _k+1_, and
    after the last step the **hand-off** turn; the first main-loop turn gets
    step 1, and any other request offering no tools (a quota probe, a title
    request) gets the fixed reply. The first main-loop turn is one that
    offers tools, or one whose user turn holds the launcher's start prompt
    (`SEED_START_PROMPT`) as a text block of its own; a title request quotes
    the prompt inside its own text, so it stays a side request. A first
    main-loop turn that offers no tools fails at step 1 as `tool_not_offered`
    ("The request offered no tools."), never answered with the fixed reply,
    so a misread of the request's tools ends in a recorded failure, not a
    baseline that exits without a hand-off. _Approved 2026-12-05 by ZK (FM20
    follow-up 4: a tool-less first seed turn fails visibly)._ A step is one assistant
    turn: its text, then its calls as `tool_use` blocks with positional ids
    (`toolu_ahseed_<step>_<call>`), `stop_reason: tool_use`, zero usage and
    a `msg_agentharbor_seed_` id, marked
    `x-agent-harbor-synthesized: manager-seed`. The agent executes the calls for real, so the session holds
    the files' bytes as they were at that moment. One script always gives the
    same turns, byte for byte;
  - the hand-off is a text turn ending `end_turn`, which closes the agent's
    tool loop (under thinking, a forwarded request whose tail answers a turn
    without a thinking block is refused by the provider). From then on the
    baseline is an ordinary one: its turns get the fixed reply, and its forks
    are forwarded. The baseline itself is never forwarded. At the hand-off
    the stage sets the baseline's fed blocks in its cache record to the seeded
    history, the cap of the first fork's cache observation;
  - a step **fails** when any of its calls' results is an error
    (`is_error`), a result is missing, or the request does not offer one of
    the next step's tools; seed calls in the history that the request neither
    answers nor follows with the hand-off (an interrupted turn) fail too. The
    stage answers once with a text turn naming the step, the call and an
    excerpt of the error, and refuses every later turn of the baseline with
    `400` (which Claude Code does not retry), so a session that believes something false is never fed or forked.
    Whether the seed was handed off or failed is kept per baseline in the
    spec's `state_dir`, so a restarted proxy answers as before; a kept state
    it cannot read counts as failed. A fork's stage (role `fork`, naming the
    same baseline and `state_dir`) reads that kept state too, and while it
    says the seed failed it refuses every Messages request of the fork with
    `400`, whatever launched the fork, so no fork of a failed baseline
    reaches the model; the server refuses to adopt such a baseline
    ([REST-Service/API.md → Adopt a Seeded Baseline](REST-Service/API.md#adopt-a-seeded-baseline)).
    _Approved 2026-12-06 by ZK (FM20 Follow-ups 3)._
  - each answered step, the hand-off and a failure are one ledger record:
    `manager_seed_turn` (the step, its tools and ids), `manager_seed_handoff`,
    `manager_seed_failed` (the step, call, tool, reason and at most 512 bytes
    of the error). The launcher hands S's forks out only after
    `manager_seed_handoff`, and reports `manager_seed_failed`. Seed turns are
    never warmed: they stand mid tool loop.
    The script's `watches` are not played yet: a script with any fails the
    launch; a fork's watches come from the first-response monitor bootstrap.
    Shown with the real Claude Code through `ah claude --manager-feed`
    (`tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`,
    `e2e_claude_code_seed_reads_current_bytes_and_hands_off`): a scripted Read
    holds bytes written just before the launch, the fork's first upstream Edit
    of that file applies, and a seed whose Read fails is refused afterwards.
    Shown in fleet mode too (`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`,
    `e2e_fleet_proxy_plays_the_seed_for_the_real_claude_code`): through the
    real fleet proxy, server and device relay, the capture session's ledger
    holds the seed's records, no request of S reaches the provider, a fork's
    turns carry the seeded history, and a failed seed's next launch is refused
    even when its spec carries no script. The tools a request offers include
    those Claude Code adds or withdraws mid-conversation (system-role
    `tool_addition` and `tool_removal` blocks, under its
    `mid-conversation-tool-changes` and `inline-tools` betas).
- **Wires.** Production reads Anthropic Messages only, the wire of Claude Code,
  the one agent this mechanism is decided for. The OpenAI Responses rule the
  measurement build used for Codex (the last `input` item that is a user
  message, skipping trailing `developer` and `system` messages; a reply ending
  in `response.completed` with zero usage; HTTP only, since a Responses
  WebSocket turn may carry only the items since its `previous_response_id`)
  stays a measurement result until a Codex mechanism is decided.
- **Unlike the bootstrap, a feed turn is not folded out of later requests.**
  The fork's requests must reach the provider carrying the fed entries and
  their fixed replies, so the provider sees an assistant turn the model did not
  write. This is the point of the design. It is the one place where Agent Harbor
  bytes stand as an assistant turn in an upstream request, and the ledger is how
  the request audit tells them from the model's own.
- **One account.** The provider's cache is per account, so the baseline and
  every fork must use one. In fleet mode the fleet proxy observes every
  request the agent sent before any stage answers it, and that observation
  writes the conversation record of decision Q119
  ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
  A baseline whose turns are all answered therefore still records its
  conversation against its capture session's account, and a fork launched
  with `continues_native_session = <baseline>` (as for any
  `--resume <uuid> --fork-session`) lands on it. No device change is needed.
  `--account` on every launch remains the way to force one particular account.
- **Cache warming at the lookback.** Feed turns write no provider cache, so a
  fork writes the entries fed since the cache last reached the baseline's
  history. Anthropic looks for an earlier cache entry only about 20 blocks
  before a breakpoint
  ([Prompt-Caching.md](3rd-Party-Agents/Prompt-Caching.md)), and each fed entry
  adds at least two blocks. The stage keeps, per baseline, in its `state_dir`
  record, the block count of the baseline's history the provider last cached:
  set by a fork's first forwarded request and by a warm call. A fork's first
  turn is its first top-level Messages request that ends in a user message
  and carries at least two blocks before it (a quota or title probe carries
  less); the blocks before that message count, capped at what the baseline
  had been fed when the fork was launched (its stage was built; a fleet
  capture session keeps this snapshot, and whether the first turn was seen,
  across a proxy restart, and a kept state that cannot be read counts as
  seen). On a feed turn whose blocks beyond that count
  exceed 20 minus the fork margin (5 by default: the fixed reply and the
  fork's question), the stage first sends the request to the provider with
  `max_tokens: 1` and without streaming, everything else as the agent sent
  it after shielding, then records the call's status and usage in the ledger,
  discards the output and answers with the fixed reply. The warm call is an
  exchange of the session like a forwarded one: it is admitted and settled by
  the spend gate; its headers come from the session's credential rewrite (in
  fleet mode the capture session's injection), with one `content-type`; it is
  replayed or detoured as a forwarded request would be, and every answer is
  reported to the fleet proxy's hooks (a held login's refresh after `401`,
  the limit book); and its account limit headers, capture record (the
  capture session's `requests.jsonl` in fleet mode), usage record, LLM API
  call event with its cost, cache-affinity record and AHR traffic capture
  are written. Those records describe it as an ordinary exchange, since
  none of them has a field for a warm call; the feed turn's ledger record
  links the two, naming in its `warm_call` the provider request id the LLM
  API call event and usage record carry and, when the session captures its
  traffic, the AHR exchange id. It has no OpenTelemetry span, plaintext artifact or request
  record of its own: those describe the agent's exchanges, and the agent's
  exchange is the answered feed turn. The feed turn waits for the warm call,
  at most 120 seconds including its replays, and is then answered either
  way. So a warm call happens only when about seven entries have been fed
  without a fork. A warm call that fails, times out, or was answered on a
  detour account is recorded and the turn is still answered; the count is not
  advanced. A request with a thinking budget (`thinking.budget_tokens`) is
  never warmed, since Anthropic requires the budget below `max_tokens` and
  changing `thinking` would change the cache; the ledger records
  `warm_skipped: "thinking budget"` once per stage: once each time the
  session's stage is built, so again after a fleet proxy reloads the capture
  session. Adaptive thinking has no
  budget and is warmed: Claude Code 2.1.322 sends `claude-sonnet-5-5`
  requests with adaptive thinking (measured 2026-11-16), so its Manager
  baselines are warmed; with `claude-sonnet-4-5` it sends a budget
  (`budget_tokens: 31999`), and such a baseline is not. Warming is Anthropic-only: OpenAI caches every
  request's prefix itself and reads any of its many earlier breakpoints
  ([§ OpenAI](#openai)), so it has no lookback to keep warm.
- **Long-lived host (role `host`).** A host that runs several sessions in
  one agent process behind one capture wrapper (claude-code-acp under
  [Manager Agent → The long-lived ACP agent host](Manager-Agent.md#the-long-lived-acp-agent-host-claude-code-acp-agy))
  cannot name a conversation at launch: claude-agent-acp 0.52.0's
  `session/new` and `session/fork` each give the session a random id the
  client cannot choose, and each session's requests name it in
  `X-Claude-Code-Session-Id`. Its spec is `{"role": "host", "state_dir":
"/abs"}`, with no conversation (a host spec that names one is invalid);
  `fork_margin_blocks` and `never_warm` keep their meaning, and the state
  directory is the process's. The host names each session to the stage
  after it has it and before the session's first prompt, with one library
  call, `ah_domain_types::manager_feed::register_host_session(state_dir,
&HostSession::Baseline { conversation })` or `HostSession::Fork {
conversation, baseline }`, which writes
  `<state_dir>/sessions/<conversation>.json` (the canonical lowercase UUID)
  atomically, mode `0600`; an id that is not a UUID, or a fork of itself, is
  refused. The stage reads the registration of each top-level Messages
  request's session when it arrives (a file read per request, and one more
  for a fork's first request, never under a lock other requests wait on). A
  registration that exists but cannot be read, does not parse or names
  another session fails closed: the request is refused with `500`, never
  forwarded, since it may be a baseline's feed turn; only a missing file
  means "not registered". Otherwise:
  - a session registered as a baseline is answered as above, under its own
    conversation: its own record in the state directory, and its id as the
    ledger record's `conversation`. Several baselines may share the process
    (the fleet manager and campaign managers, a rolling restart's new
    baseline);
  - a session registered as a fork is forwarded, and its first turn advances
    its baseline's record, capped at what that baseline had been fed when the
    stage first saw a request of the fork (the host serializes feeds and
    forks, which makes this exact). The stage keeps what it knows of forks in
    memory, at most 4096 at once: past that it forgets the forks whose first
    turn it read, and when none can be forgotten a new fork is not tracked. A
    fork the stage does not know (unregistered, untracked, or seen again
    after being forgotten) costs warm calls, not correctness: unregistered or
    untracked, it advances no record and the next warm call comes sooner
    than needed; forgotten and seen again, its later request may over-claim
    what was cached, and the next warm call comes later than needed;
  - every other session (unregistered, or a request sent before its
    registration) is forwarded and read by nothing.

  The stage never removes a registration; the host may delete the file when
  it closes the session. A wrapper restarted with the same state directory
  keeps the registrations and records, but not what it knew of forks. The
  thinking-budget skip is recorded once per stage, for all its baselines.
  The launcher takes role `host` only for the host's claude-code-acp
  process: `ah agent start --agent acp --acp-agent-cmd <a Claude Code ACP
adapter> --manager-feed '{"role":"host",…}'`; roles `baseline` and `fork`
  stay `--agent claude` only. Role `host` runs only in the local wrapper: a fleet capture session
  refuses it (`manager_feed role host runs only in the local wrapper`), since
  the registrations are files on the device. Shown with the real
  claude-code-acp against the scenario mock
  (`manager_fork.rs`,
  `e2e_claude_code_acp_host_feeds_its_baseline_and_forwards_its_fork`) and
  on both transports (`crates/llm-api-proxy/tests/manager_feed.rs`,
  `a_host_answers_its_registered_baselines_*`).

### Prefix normalization (Manager forks)

_Serves: [`FM-AREQ34`](Manager-Agent.md#fm-areq34-each-agents-manager-session-mechanism-is-the-most-efficient-one-buildable), [`FM-AREQ37`](Manager-Agent.md#fm-areq37-claude-code-acp-and-agy-have-decided-manager-mechanisms)._

The proxy rewrites the unstable details that a forked or resumed session puts
early in its requests back to the values its baseline sent, so that the fork
reads the baseline's provider cache. The technique, how a request is matched
to its baseline and the risks are in
[Manager Agent → Prefix normalization](Manager-Agent.md#prefix-normalization-g).

◐ **Production for agy** (operator decision 2026-11-15, `FM-AREQ37`: agy's
Manager sessions are in-process `ForkConversation` forks with prefix
normalization), in `llm_api_proxy::prefix_normalization`:

- **Enabling.** The stage is off unless the launcher hands the session's
  interception a spec (`ah_domain_types::prefix_normalization::PrefixNormalizationSpec`)
  naming the rules to apply, at least one, each once:
  `{"rules": ["agy_conversation_id", "agy_fork_notice"]}` for agy's decided
  mechanism. In local mode it is the capture wrapper's option
  `--prefix-normalization <json>`; in fleet mode the capture-session
  request's `prefix_normalization` field, which the capture session keeps, so
  a session the fleet proxy reloads after a restart keeps its stage (the
  fleet path is shown only at the capture-session level, not end to end). A
  spec
  that does not parse or validate fails the launch (the fleet proxy refuses
  the capture session as an invalid request naming `prefix_normalization`):
  the Manager asked for the stage, and a fork without it pays its prefix on
  every event. Only the Manager's own launches set it, never a normal session:
  the model sees the baseline's values, not its own (below). The launcher
  option is `ah agent start --prefix-normalization <json>`, which the
  long-lived ACP agent host
  ([Manager Agent → The long-lived ACP agent host](Manager-Agent.md#the-long-lived-acp-agent-host-claude-code-acp-agy))
  sets for its agy process. It takes the same spec, validated when the
  command line is parsed, for agy only: `--agent agy`, or `--agent acp`
  whose `--acp-agent-cmd` runs `agy` (the host's launch; the ACP adapter
  mapping that also chooses the launch's egress endpoints maps `agy` to
  agy), and like
  `--manager-feed` it fails the launch rather than run without the stage: a
  launch handed to a server, run in a devcontainer or VM, or not captured is
  refused. It goes to the capture wrapper as `--prefix-normalization`, or, in
  fleet mode, to the capture-session request as `prefix_normalization`; a
  launch that joins its recorder's capture session must find the same spec in
  that session's request.
- **Rules.** A closed list, each recognised by its shape, never by who sent
  the request (an in-process fork shares its parent's process and
  credentials):
  1. **`agy_conversation_id`.** An agy conversation's system instruction
     (`request.systemInstruction`, or a bare Gemini body's
     `systemInstruction`) names its own `Conversation ID: <uuid>` and its
     artifact directory, which holds the same id, so a fork's instruction
     differs from its parent's and a Gemini prefix starts there. The stage
     remembers, per system instruction with the id masked, the first id it
     saw, and gives a later conversation with the same instruction that id
     back, in the system instruction only. Its memory is the stage's: one
     stage must see the baseline and its forks, which the long-lived host
     does by running them in one agy process behind one capture wrapper. A
     stage built anew (a restarted wrapper, a reloaded fleet capture
     session) remembers nothing, and the first conversation it sees becomes
     its instruction's baseline. It remembers at most 256 instructions; past
     that a new one is neither remembered nor rewritten.
  2. **`agy_fork_notice`.** A `ForkConversation` fork sends one more user turn
     than its parent, right before its own question: a `<SYSTEM_MESSAGE>`
     holding a `<fork_notice>` that the conversation was branched and its
     artifact directory moved (about 300 tokens; agy 1.4.7 and 1.5.5,
     [Manager Agent → Results (2026-11-15)](Manager-Agent.md#results-2026-11-15-cache-parity-for-claude-code-acp-agy-on-claude-and-agys-in-process-fork-codex-and-opencode-blocked-on-the-hub)).
     Continuing forward never sends it. The stage drops every `user` turn of
     the request's Gemini `contents` whose parts are all text and whose text
     holds a whole `<fork_notice>` element and a `<SYSTEM_MESSAGE>`, which
     includes a turn that quotes a whole notice in a `<SYSTEM_MESSAGE>` (see
     Risks); a turn quoting part of a notice, a model turn or a turn with a
     file is kept.

  Both rules are needed for agy's measured parity: without the first a fork
  shares nothing past the start of its system instruction (§ Results
  (2026-11-14)), without the second it reads the notice uncached on every
  event (§ Results (2026-11-15)). **Both rules ship** (operator, 2026-11-16,
  as relayed by the Manager's upgrade agent): the decision names "rule 4",
  and every measured row it rests on also ran `agy_conversation_id`. The
  operator approved agy's in-process fork with prefix normalization on those
  measurements, and required that all Manager mechanisms have equal caching
  results, which agy reaches only with both rules.

- **Risks.**
  - `agy_conversation_id` rewrites by content, so it also rewrites a later
    _baseline_ with the same system instruction: after a rolling restart in
    the same agy process, the new baseline is told the first baseline's id
    and artifact directory; and a stage built anew whose first request is a
    fork's makes that fork's id the baseline's from then on. Prefix and cache
    are unaffected, and the Manager's sessions write no artifacts; a
    launcher that needs each baseline's own id must not enable the rule, or
    ☐ must tell the stage which conversations are forks (as the
    journal-feed stage's host role is told its sessions).
  - `agy_fork_notice` drops a matching turn wherever it stands, including a
    journal entry that quotes a whole notice inside a `<SYSTEM_MESSAGE>`;
    restricting it to the turn before the question would break the fork's
    later requests, which carry the notice deeper in their history.
- **Where it runs.** On every `POST` of the session whose body the proxy can
  decode (`Content-Encoding` gzip or deflate, or none) and parse as JSON, on
  any endpoint (agy's Cloud Code requests are not Messages requests), after
  secret shielding and before the journal-feed stage, on HTTP/1.1 and HTTP/2.
  A rewritten body is re-encoded in the request's own encoding.
- **Audit.** Each rewrite is one record in the session's synthesized-turn
  ledger (`<out-dir>/synthesized-turns.jsonl`; in fleet mode the capture
  session's directory) of kind `prefix_normalization` with origin
  `agent_harbor_rewritten`, written before the rewritten request is forwarded:
  the request's path (no query), the rules that rewrote it, the conversation
  id replaced and its replacement, and the number of turns dropped. The first
  id remembered for an instruction is recorded too
  (`baseline_conversation_id`), so the audit can name the baseline a later
  rewrite restored. Never request content. A rewrite the ledger cannot record,
  or that cannot be re-encoded, is not made: the request is forwarded as the
  agent sent it.

Shown by `crates/llm-api-proxy/tests/prefix_normalization.rs` through the
real MITM on both transports, and with agy 1.5.5 against the scenario mock by
`tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`
(`e2e_agy_fork_prefix_through_the_production_stage`, with and without the
fork-notice rule).

☐ **Measured only, not in production.** Claude Code's first-request
`# Environment` message (its re-encoding as a string on resume and fork) and
Codex's message `id` (each `codex exec fork` process gives its first developer
message a new id with the same text; the rule gives a message the first id
seen for the same `prompt_cache_key`, role and content) stay in the proxy's
test-only measurement build (`manager_prefix_norm_poc`, feature
`manager-feed-poc`). Neither gave a reproducible saving live, and no decided
mechanism uses them.

### Injected notes

The Active Proxy also **adds** to provider output: the `proxy-inject` delivery
tier appends an Agent Harbor system note carrying a session's queued
notification events to an upstream response
([Agent-Notification-Channel.md](Agent-Notification-Channel.md#active-proxy-delivery-proxy-inject)).
That is not a correction — no provider item is changed, and the note is never
presented as the model's — but it puts Agent Harbor bytes into a provider
response, so the provider-original response must stay recoverable and the note
must stay distinguishable from it. Hiding either from trusted audit is a
non-goal.

- **Insertion only.** The note goes at a structured-item boundary, after
  everything the model produced, in the response's own wire format. Every
  provider byte reaches the agent unchanged and in order. The one exception is
  a Chat Completions JSON `content: null`, which the note's text replaces, and
  the record names it. Provider identifiers, tool calls, ordering and the stop
  reason are untouched (§ "Identifier preservation").
- **Recorded before delivery** in the synthesized-turn ledger as an
  `agent-harbor.synthesized-turn.v1` record of kind `notification_note`, with
  `origin: agent_harbor_injected`. It holds the note id, the notification ids
  and each event's kind and trust, the wire and streaming flag, the claiming
  route, and the exact inserted bytes with their SHA-256. A `provider_original`
  object gives the provider's response id, `modified: false`, the offset in the
  provider's (shielded) bytes where the note was inserted, and the provider
  bytes it replaced, if any. On a WebSocket the offset counts provider messages
  (`offset_unit: websocket_messages`), and the note is its own messages. Taking
  the recorded bytes out at that offset gives
  back exactly what the provider sent, and the trusted capture stores those
  bytes as received. The record holds the note as delivered, including the
  event text it quotes from the session's own queue; like the rest of the ledger it
  holds no request or response content. ☐ Under a `third_party_no_store` grant the
  record keeps the ids, the kinds, the offset and the SHA-256 of the inserted bytes, and
  not the bytes themselves; the trusted capture is refused under such a grant anyway,
  so nothing restores the provider's bytes from them. After a restart the proxy no longer
  folds or carries such a note. _Design choice, 2026-12-27._ A note the ledger cannot record is not
  delivered. A proxy path that holds the whole response (the managed proxy)
  checks that the noted body is still one its agent can read **before** it
  claims the note's events and records the note, so a body that would fail
  that check consumes nothing and the provider's body is delivered instead.
- **Next-request convergence.** When the agent replays the note, the proxy folds
  it out of the model's turn into the following turn before the request goes
  upstream. So the provider is sent its own turn back, and the model is shown
  the note as Agent Harbor's text, not its own. When the client continues
  the noted response by `previous_response_id` (OpenAI Responses, including
  over a WebSocket) and so never replays it, the proxy carries the note into
  that request as a user message instead. The record keeps the note's text, so
  a restarted proxy can still carry and fold it. Every proxy path folds only
  notes whose id and text match a record in the session's ledger: note-shaped
  text the model wrote stays its own. A path handed no note spec folds by the
  session's ledger when it knows where it is (the transparent-capture proxy's
  capture directory), and otherwise folds nothing. A
  `notification_note_folded` record marks the first such request.
- **Never reported as provider output.** Expected tool events and LLM API call
  records are taken from the provider's response. The managed proxy keeps the
  provider's response beside the noted one for exactly those consumers.

## Asynchronous question rewrite

_Serves: AP-AREQ1._ It is built in the transparent-capture MITM
(`crates/llm-api-proxy/src/question_rewrite/`). The general correction pipeline
above (M5/M6 of [Active-Proxy.milestones.org](../milestones/Active-Proxy.milestones.org))
is not a prerequisite. The rewrite is a **tool substitution**, not a
correction. It deliberately changes the tool the model chose, so it is never
`silent_safe`. It runs only when the operator enables it, independently of
`active-proxy.mode`, and the operator's configuration names the one command
it may substitute (§ "No authority expansion": the target command is
operator-authorized, and the agent's own permission, approval and sandbox
policy still governs running it).

### Configuration

```toml
[active-proxy.rewrite-sync-questions]
enabled = false                                   # the default
tools = ["AskUserQuestion", "ask_question", "request_user_input"]
target-cmd = "fleet-ask submit-from-tool"         # or "ah feedback create --from-tool"
extra-args = []                                   # passed to target-cmd before --tool
payload = "auto"                                  # auto | file | heredoc
payload-dir = "/tmp"                              # where file payloads go
```

| Source                                            | Keys                                                                                                                                                                                                                                                                                                                                                |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Config file                                       | `[active-proxy.rewrite-sync-questions]` as above (`enabled`, `tools`, `target-cmd`, `extra-args`)                                                                                                                                                                                                                                                   |
| Environment (`ah` → proxy launch)                 | `AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS` (`on`/`off`), `…_TOOLS` (comma-separated), `…_TARGET_CMD`, `…_EXTRA_ARGS` (unit-separator `\x1f`-joined), `…_PAYLOAD`, `…_PAYLOAD_DIR`                                                                                                                                                                     |
| Proxy CLI (`raw-tls-mitm`, `raw-tls-mitm-launch`) | `--rewrite-sync-questions`, `--rewrite-sync-questions-tool <NAME>` (repeatable; replaces the default list), `--rewrite-sync-questions-target-cmd <CMD>`, `--rewrite-sync-questions-extra-arg <ARG>` (repeatable), `--rewrite-sync-questions-payload <MODE>`, `--rewrite-sync-questions-payload-dir <DIR>`, `--rewrite-sync-questions-ledger <PATH>` |

An environment value overrides the config file key by key; `ah` exports the
effective value to the proxy it launches. Validation fails the launch, not the
rewrite: each word of `target-cmd` and each tool name must match
`[A-Za-z0-9_./:@%+=,-]+`, and `payload-dir` must be an absolute path of those
characters. An extra argument may be any string without NUL and is
single-quoted for the shell. `target-cmd` defaults to
`fleet-ask submit-from-tool` (the fleet adapter, R81).
`ah feedback create --from-tool` is the native target
([Agent-Feedback.md](Agent-Feedback.md#asynchronous-questions-from-the-llm-proxy)).

### Mechanism

1. **Live tool catalog.** For each inference request the proxy reads the tool
   declarations the agent sent (Anthropic `tools[].input_schema`, Chat
   `tools[].function.parameters`, Responses `tools[].parameters`, Gemini
   `tools[].functionDeclarations[].parameters|parametersJsonSchema`, the Code
   Assist `request` envelope included). It selects the first declared shell
   tool in this order: `Bash` (Claude Code), `exec_command`, `shell_command`,
   `shell` (Codex), `run_command` (AntiGravity), `run_shell_command` (Gemini
   CLI). A tool reachable only inside a Codex `type: "custom"` JavaScript host
   is not declared callable and does not count.
2. **Complete-tool-call gate.** A response tool call whose name is in `tools`
   is held, with every later byte of the response, until the call is
   complete: Anthropic `content_block_stop`; Chat a `finish_reason`; Responses
   `response.output_item.done`; Gemini each chunk (its parts are whole); JSON
   bodies at their end. Bytes before the call stream unchanged.
3. **Rewrite.** The call becomes a call of the shell tool, running one of:

   ```text
   <target-cmd> [<'extra-arg'> …] --tool <name> --payload-file <payload-dir>/ah-syncq-<12 hex>.json --unlink
   <target-cmd> [<'extra-arg'> …] --tool <name> <<'AHQ_<6 hex>'
   <raw JSON arguments>
   AHQ_<6 hex>
   ```

   The payload is the call's raw JSON arguments: the argument bytes the
   provider sent for a string carrier (Anthropic `partial_json`
   concatenation, Chat/Responses `arguments`), and the compact JSON
   serialization of Anthropic JSON `input` and Gemini `args`. `payload =
"file"` writes it to a new `0600` file (never an existing one) and passes
   its path. The target reads the file and removes it (`--unlink`). With
   `heredoc`, the payload is the target's stdin, in a here-document whose
   single-quoted delimiter turns off every expansion in its body (POSIX Shell
   Command Language §2.7.4). The delimiter is `AHQ_` and six hex digits of the
   payload's digest, re-drawn until no line of the payload equals it. Either
   way no quote, backtick, `$(…)`, newline or Unicode in the question can
   reach the shell. `auto` (the default) is `file` for a proxy that launched
   the agent on its own host (`raw-tls-mitm-launch`), and `heredoc` for any
   other proxy (`raw-tls-mitm`), which cannot write the agent's filesystem.
   `payload-dir` must be visible to the agent. An agent sandbox with a
   private `/tmp` needs a shared `payload-dir`, or `payload = "heredoc"`. A
   payload file that cannot be written is sent as a here-document.

   **Tokens.** The rewritten call is replayed in the agent's history on every
   later turn (full-history replay), so each of its tokens is paid again per
   turn, as input to the model. A `file` payload leaves only about 20 tokens
   there (the command and a path), and the question text is never
   duplicated. A here-document carries the JSON once, as written. Base64, by
   contrast, is 4/3 of the bytes and about 2.5 times the BPE tokens, because
   random base64 substrings rarely merge. The explanation field is two words
   for the same reason.

   The shell tool's arguments are built from its declared schema. The command
   goes in `command`, `cmd` or `CommandLine`. An `array` command is `sh -c
<command>` for a here-document, or the file payload's argv itself. A
   declared `description`/`toolSummary`/`justification` gets `Async
question`. A required `WaitMsBeforeAsync` gets `30000`. A required
   `SafeToAutoRun` gets `false`, never `true`. A required field outside this
   table means the call passes through unchanged. The rewrite keeps every
   identifier (`tool_use` id, `call_id`, item id, Gemini `functionCall.id`) and
   every repeated representation (Responses `output_item.added`, argument
   delta/done events, `output_item.done`, and the item's copy in
   `response.completed`).

4. **Command routing.** The delivered command is what the command-routing
   allowlist is populated from, before the bytes are released (§ "Tool
   execution and command routing").
5. **Execution.** The harness runs the command on the agent's host.
   `target-cmd` reads the payload (the file, else stdin), submits the question asynchronously (with
   its file packaging and triage), and prints the question id, its status and
   the commands to poll or wait for the answer. That output is the tool result
   the model reads. `target-cmd` must exit 0 once the question is accepted.

### Fallback and ledger

The original call passes through untouched (and any payload file is
removed) when the option is off, when the
catalog has no recognized shell tool, when the arguments are not a complete
JSON object, when the shell schema needs a field the table cannot fill, when
the body is content-encoded, when a held response exceeds 8 MiB, on a
WebSocket transport, and when the ledger cannot record
the rewrite. A question is never swallowed or truncated.

Every rewrite and every pass-through of a question call is recorded **before
delivery** as one `agent-harbor.question-rewrite.v1` JSON line in
`<out-dir>/question-rewrite-ledger.jsonl` (or the `--rewrite-sync-questions-ledger`
path). A line holds `decision` (`rewritten` | `passthrough`), `reason`,
`wire`, `streaming`, the original tool name, call id, shell tool,
`target_cmd`, `payload_mode` and `payload_file`, and the SHA-256 and byte length of the original payload and of
the delivered arguments. It holds no question text. The rewritten call is
what the agent replays next; the proxy does not fold it back. The record's
call id and delivered-arguments digest are what the M6 convergence checker
compares the replayed history with.

## Modes and failure behavior

| Mode      | Behavior                                                                            |
| --------- | ----------------------------------------------------------------------------------- |
| `off`     | No rule evaluation or buffering beyond existing proxy requirements                  |
| `observe` | Evaluate and record proposals; forward provider-original bytes                      |
| `correct` | Apply `silent_safe` rules; pass through ambiguous, unsupported, or failed items     |
| `enforce` | Apply `silent_safe` rules and block invalid in-scope items that cannot be corrected |

`correct` is the first production target and remains opt-in. `enforce` is not a
global fail-closed switch: it applies only to explicitly enumerated item/rule
scopes. Unknown provider events and out-of-scope items still pass through.

A blocked item is surfaced through an adapter-qualified terminal error or tool
error that the client can consume. If no safe representation exists, the proxy
terminates the response with an explicit recorded failure. It MUST NOT leave the
client waiting for an item completion event that will never arrive.

Per-rule failure policy is `passthrough` or `block`; repository configuration may
only make a trusted policy stricter. A proxy crash, decoder failure, buffer
overflow, timeout, or ledger failure follows that rule's policy and emits a
typed event. There is no silent fallback that applies an unvalidated partial
correction.

## Configuration surface

Illustrative configuration:

```toml
[active-proxy]
mode = "off" # The product default; observe/correct/enforce require explicit opt-in.
default-failure-policy = "passthrough"
max-item-bytes = 1048576
max-open-items = 16
max-buffer-ms = 30000
max-plugin-ms = 100
mutation-pipeline = [
  "direnv-enforcer/wrap-simple-command",
  "code-formatter/pre-write-whole-file",
]

[[active-proxy.plugin]]
id = "direnv-enforcer"
enabled = false
protocol = "active-proxy-plugin/1"
failure-policy = "passthrough"

[[active-proxy.plugin]]
id = "code-formatter"
enabled = false
protocol = "active-proxy-plugin/1"
failure-policy = "passthrough"

[[active-proxy.rule]]
id = "direnv-enforcer/wrap-simple-command"
enabled = false
project-markers = [".envrc"]
wrapper-revision = "sha256:<direnv-executable-and-policy-digest>"

[[active-proxy.rule]]
id = "code-formatter/pre-write-whole-file"
enabled = false
formatter-revision = "sha256:<formatter-and-config-digest>"
```

The final schema belongs in [Configuration](Configuration.md). At minimum,
Active Proxy mode, rule enablement, catalog trust roots, external helper
permission, plugin identity/digest, plugin capability grants, failure policy,
and plaintext capture are security-critical values subject to the monotonic
policy floor. `ah config --explain-security` must show the requested and
effective values. `off` starts no plugin process and adds no Active Proxy item
buffering; an installed Extension is not implicit authorization to leave `off`.

## Provider qualification and evidence requirements

Qualification is attached to this tuple:

```text
provider
API surface and endpoint family
model family
third-party client and version range
transport
continuation mode
authentication mode when it changes the endpoint
provider-profile revision
```

Support for one tuple does not imply support for another.

### Evidence levels

| Level                 | Required evidence                                                         | Permitted runtime behavior    |
| --------------------- | ------------------------------------------------------------------------- | ----------------------------- |
| `planned`             | Questions and experiment design only                                      | Off                           |
| `docs_only`           | Current primary documentation and field map                               | Observe metadata only         |
| `captured`            | Sanitized real-client request/response shapes for all used transports     | Decode and observe            |
| `fork_verified`       | Controlled original/corrected/original/corrected cache experiment         | Correct text markers in a lab |
| `tool_verified`       | Real streamed tool correction with execution and next-request convergence | Bounded opt-in prototype      |
| `production_eligible` | Failure, security, cost, TTL, concurrency, and regression evidence        | Opt-in production rule set    |

### Mandatory experiment matrix

Each provider dossier must record exact requests, usage fields, model/client
versions, timing, and repeated trials for:

1. cold baseline and ordinary append-only cache hit;
2. first corrected branch request;
3. second corrected branch request;
4. revisit of the original sibling;
5. revisit of the corrected sibling;
6. same prompt under a different cache-affinity identity;
7. an actual streamed tool-call correction and execution;
8. next-request history and tool-result convergence;
9. full-history and provider-stateful continuation modes;
10. every supported transport and compression combination;
11. concurrent branch creation and provider cache-availability timing;
12. TTL expiry/refresh and breakpoint/lookback depth;
13. compaction, side-conversation, fork, and subagent features of each supported
    client;
14. malformed, oversized, cancelled, disconnected, and duplicated streams;
15. cost comparison against an uncorrected control that requires a repair turn.

Cache conclusions use provider-reported accounting, not latency alone. A field
that is absent or always zero is treated as unknown unless a subsequent observed
read proves a write occurred.

### Evidence hygiene and reproducibility

- Live tests are manual and never part of ordinary CI.
- Raw captures containing credentials are gitignored, access-restricted, and
  deleted after sanitized derivations are produced.
- Sanitized fixtures contain no authorization headers, cookies, account IDs,
  raw cache keys, secrets, or private prompts.
- Every result records date, region when known, provider/API, model, client,
  request shape hash, rule revision, trial count, and confidence.
- Documentation claims and empirical claims are labeled separately.
- Contradictory provider documents are both cited; the implementation uses the
  conservative intersection until experiments resolve behavior.
- Provider/client/model upgrades demote affected profiles until capture and
  convergence tests pass again.

## Automated test strategy

### Pure rule tests

- table and property tests for parser/render round trips;
- idempotence and determinism across locale and environment changes;
- unique-repair, ambiguous-repair, and no-repair cases;
- authority-non-expansion checks;
- fuzzing for JSON, shell, argv, Unicode, nesting, and size limits;
- pinned grammar and formatter version mismatch tests.

### Protocol codec tests

Golden fixtures cover non-streaming JSON, split SSE data lines, arbitrary chunk
boundaries, HTTP/2, WebSocket text/binary frames, repeated done/completed forms,
parallel calls, cancellation, unknown events, malformed JSON, compression, and
disconnects. Unchanged fixtures must round-trip byte-for-byte where the protocol
permits it.

### Extensions management integration tests

Tests publish a signed fixture Extension containing UI, agent-native, and Active
Proxy parts into the ordinary local Marketplace, then drive the real `ah extensions`
install/info/enable/update/revoke/remove flows. They assert:

- the closed part discriminator routes each part only to its declared runtime;
- response-mutation grants, executable digests, rules, target ownership,
  capabilities, resources, and capability-bearing/session-affecting status are visible
  before installation;
- one invalid, unknown, incompatible, duplicate, or path-escaping part rejects
  the entire multi-part install without executing code;
- Extension enablement alone cannot evaluate an item; independent session mode and
  rule selection are required;
- the manager emits a digest-pinned immutable session plan, ordinary updates
  affect new sessions only, and emergency revocation follows the active lease
  policy without an in-item hot swap;
- the shared per-plugin update policy compares the normalized Active Proxy
  capability envelope, blocks a changed write target under same-capabilities,
  and publishes/suppresses/resurfaces the common Inbox update condition without
  changing an existing session plan;
- neither the central manager nor the daemon-owned `PluginHost` observes or
  forwards an `item/evaluate` payload.

Latency-isolation tests run a healthy plugin concurrently with a plugin that
stops reading stdin, floods stdout/stderr, saturates its queue, delays a result,
crashes, or exhausts a brokered facility. The faulty plugin reaches its own
stage deadline/circuit breaker, while disjoint plugins and sessions continue
within their budgets. A same-item ordered mutator dependency is expected to pay
at most the faulty stage's budget and then roll back or block atomically; the
test does not misclassify this required semantic wait as an isolation failure.

### Focused proxy integration tests

A provider-shaped local TLS/WebSocket server emits fragmented invalid tool
items. These focused tests exercise arbitrary framing and failure injection
without paying the cost of a third-party agent process. They assert:

- no partial eligible item reaches the client;
- the complete corrected stream is internally consistent;
- the corrected allowlist entry is acknowledged before release;
- provider identifiers survive every repeated representation;
- provider-original and corrected digests differ and correlate;
- timeout, crash, malformed output, cancellation, and disconnect follow the
  configured atomic pass/block behavior;
- secret shielding and rehydration ordering does not leak plaintext.

Passing focused tests is necessary but cannot qualify an agent integration. The
real-agent tests below are the decisive evidence that an agent accepts the
rewritten response and adopts the corrected history.

### Production-path scenario integration tests

The canonical end-to-end test extends the existing scenario harness described
by [Designing Automated Tests](../docs/contributors/Designing-Automated-Tests.md),
the [ACP Scenario Test Design](../tests/e2e-tests/acp-client-runs-scenario/ACP-Scenario-Test-Design.md),
and the [Scenario Format](Scenario-Format.md). It mocks only the LLM service and
runs the third-party agent, Agent Harbor launch mode, MITM, Active Proxy,
plugins, action routing, and tool execution for real.

```text
real third-party agent, launched by a normal production mode
  -> real provider hostname and native provider protocol
  -> standard raw-tls-mitm-launch instance, with Active Proxy enabled
  -> second llm-api-proxy test-server instance, serving one scenario
```

The harness starts the scenario server on a child-owned dynamic port and then
uses the normal production launcher to create the foreground MITM. The agent is
not given a localhost provider base URL. The same connect redirect, per-session
CA injection, provider-host routing, authentication bootstrap, and native/ACP
launch logic used by production routes its inference traffic to the foreground
MITM. The foreground instance routes only the configured inference endpoints to
the scenario server; unexpected egress fails the test. Both proxy processes are
health-checked, bounded by watchdogs, and reaped on every exit path.

Before launch, the harness publishes and installs the pilot plugin Extensions
through the ordinary signed local Marketplace, enables them through the normal
effective Extension resolver, and independently opts the session into the selected
Active Proxy rules. It never supplies a test-only executable path to the proxy.

The foreground Active Proxy and scenario backend use independent request logs.
The foreground log is the source of truth for what the agent sent after seeing
a rewrite. The backend log proves that the same corrected history was actually
forwarded upstream. Assertions normalize provider-native histories into logical
assistant item, tool call, and tool-result records; they do not rely on raw
substring searches or one provider's JSON layout.

#### Canonical mixed-rewrite scenario

The committed scenario is deliberately not a sequence in which every response
changes. It exercises, in one continuous real agent session:

1. an already canonical whole-file write that the formatter leaves unchanged;
2. an eligible simple command that the direnv plugin wraps;
3. an already correctly wrapped command that remains unchanged by idempotence;
4. an unformatted whole-file write that the formatter corrects before release
   when the agent exposes a genuine complete-content write tool;
5. a terminal assistant response with no plugin-eligible item.

Each tool item before the terminal response produces a real tool result and
another provider request, allowing the scenario server to advance exactly as it
does for an ordinary agent loop. Per-agent tool profiles translate the
scenario's provider-neutral `runCmd` and `writeFile` actions to the real tool
names and argument shapes used by that agent. When an agent can write files only
through a shell tool, the formatter must record an ineligible whole-file
decision and leave that turn unchanged; v1 does not pretend that a
shell-generated file is a typed complete-content write. Every agent still
exercises the direnv rewrite, while the formatter-eligible matrix subset
exercises both plugins. Project fixtures contain an explicitly allowed `.envrc`, pinned
formatter configuration, and observable command/file effects. Provider-original
values use distinctive sentinels so tests can prove their absence from corrected
follow-up history.

For every correcting turn, the test must prove all of the following:

- the scenario backend emitted the provider-original item and the foreground
  ledger recorded its original digest;
- the expected plugin alone claimed the eligible target and the committed
  decision records its rule, process generation, and corrected digest;
- the agent received one coherent corrected item without protocol, stream,
  session, approval, or tool-decoding errors;
- the corrected command or corrected file bytes were executed exactly once,
  with the original provider call identifiers attached to the result;
- the next request received by the foreground MITM contains the corrected
  assistant/tool item and matching tool result, and does not contain the
  provider-original sentinel;
- the request received by the scenario backend has the same normalized
  corrected history, proving the foreground proxy forwarded it;
- unchanged turns are unchanged, do not acquire spurious ledger corrections,
  and do not trigger repair/retry turns from the agent;
- the warm plugin processes are reused for the session and invoked only for
  complete eligible logical items.

The primary test lives in the existing
`tests/e2e-tests/acp-client-runs-scenario` suite. A shared production Active
Proxy harness is extracted from the already proven transparent-MITM setup rather
than duplicating CA, redirect, route, or agent-launch construction in a new test
framework.

#### Real-agent qualification matrix

The correction scenario is a mandatory row for every local third-party agent in
the canonical production software catalog. The current catalog is OpenCode,
Codex, Claude Code, Goose, Grok, Gemini, Qwen, Copilot, Amp, Cursor, and
AntiGravity. `MockAgent` cannot satisfy any of these rows. Cloud-only services
without a local third-party process belong to provider qualification, not this
client-compatibility matrix.

For each agent, the matrix runs every supported production launch surface that
owns distinct response or history handling. ACP is used where it is a real
supported production surface; Native TUI or headless native launch is used where
ACP is absent or cannot be exercised hermetically. Lack of ACP support therefore
does not omit Amp, Cursor, Copilot, Gemini, or AntiGravity. Each cell uses the
agent's native provider protocol through the standard MITM. A missing protocol
adapter, scenario tool mapping, packaged binary, or request-history normalizer is
a visible failed qualification requirement, not a passing skip. Developer runs
may filter unavailable agents, but the release qualification environment must
contain and run the complete catalog.

An agent's genuine lack of a typed whole-file tool is not an omitted agent row.
That row must still run with both plugins installed, prove the formatter's typed
ineligibility decision, and pass the direnv correction and corrected-history
assertions. The formatter correction assertion is additionally mandatory for
every agent profile that does expose a complete-content write field.

The full Cartesian product of fragmentation, plugin faults, and provider wire
variants remains at the focused proxy layer. The expensive real-agent gate is:

| Dimension         | Required real-agent coverage                                                                      |
| ----------------- | ------------------------------------------------------------------------------------------------- |
| Agent             | Every canonical local third-party agent                                                           |
| Launch            | Every distinct supported production response/history surface                                      |
| Provider wire     | The agent's canonical native production profile                                                   |
| Active Proxy mode | `correct` with both pilots installed; `off` and `observe` controls once per distinct wire adapter |
| Scenario          | One mixed unchanged/direnv/unchanged/formatter-or-ineligible/terminal session                     |
| Platform          | Every platform on which that agent and production MITM mode are supported                         |

Additional real-agent regression cells cover atomic passthrough after a plugin
crash, an overlapping-plugin configuration rejected before agent launch, and
native-hook coexistence for clients that expose a competing mutator. Those cells
may use one representative agent per distinct hook or wire behavior; the
corrected-worldview scenario itself always runs for the entire catalog.

Each test writes the agent transcript, foreground MITM request log, scenario
backend request log, plugin protocol log, rewrite ledger, command trace, and
filesystem evidence to a unique test directory. Successful tests print minimal
output. Failures print only artifact paths and sizes, consistent with repository
test policy.

### Live-provider qualification

Live tests use a bounded budget, explicit operator opt-in, disposable prompts,
and the provider evidence matrix above. Results are research evidence, not CI
gates. Production code is validated against sanitized provider-shaped fixtures
derived from those captures.

## Rollout

1. **Observe:** ship protocol normalization, rule proposals, ledger, convergence
   checking, and metrics with no downstream mutation.
2. **OpenAI lab prototype:** have M13 reproduce the full-history Codex fork and
   promote that surface to `fork_verified`; only then correct a synthetic
   streamed tool argument in the lab-correction stage.
3. **Direnv pilot:** run the first correcting subprocess plugin for explicitly
   selected sessions, limited to typed simple commands and an already allowed
   `.envrc`.
4. **Formatter pilot:** add whole-file pre-write formatting and then exercise
   the ordered pipeline, overlap rejection, atomic rollback, and native-hook
   ownership rules with both pilots installed.
5. **Grammar and schema follow-ons:** ingest a pinned Reprobuild grammar subset
   and add bounded tool-schema canonicalization only after pilot evidence proves
   the transaction contract.
6. **Runtime decision:** use measured pilot latency, memory, packaging, sandbox,
   and authoring results to decide whether a Python, JavaScript, Lua, or Wasm
   adapter is worth implementing. Retain subprocess-only operation if it meets
   the budgets.
7. **Additional providers:** promote Anthropic, Gemini, and xAI tuples
   independently through all evidence levels.
8. **Adaptive production:** enable only rule/profile pairs whose controlled
   evaluation shows convergence, no correctness regression, and positive net
   benefit.

## Acceptance criteria

### First correcting provider-profile release

- One provider profile has reached `tool_verified` for a real third-party agent.
- A complete streamed tool item is corrected consistently across every provider
  event representation.
- The corrected action is registered before release and is the action actually
  executed.
- The next provider request contains the corrected history and matching result.
- Original and corrected sibling histories remain measurable, and the cache
  penalty is reported from provider usage fields.
- The original branch can be revisited without a forced full-session cache miss
  on the qualified profile.
- Observe, passthrough, block, overflow, cancellation, and disconnect paths have
  automated regression coverage.
- Pipeline ordering, overlapping-write rejection, validator precedence, atomic
  rollback, and equivalent native-hook detection have automated regression
  coverage.
- Pilot plugins are installed, enabled, resolved, version-pinned, updated, and
  revoked through the ordinary Extensions/Marketplace management plane; no
  executable-path side channel is required.
- A hung or flooding plugin cannot backpressure another plugin or session, and
  an ordered same-item dependency pays no more than the offending stage's
  declared deadline before atomic failure handling.
- No raw credential or secret is written to fixtures, logs, or ordinary AHR
  events.
- Configuration provenance and the security policy floor are explainable.

### Multi-agent production qualification

- The production-path mixed-rewrite scenario passes for every canonical local
  third-party agent and every distinct supported response/history launch
  surface; no `MockAgent`, direct localhost base-URL override, or inactive MITM
  substitutes for a required cell.
- `off` and `observe` controls pass for every distinct provider wire adapter.
- A missing packaged agent, provider adapter, scenario tool mapping, history
  normalizer, or MITM route fails qualification instead of shrinking the
  required catalog.

## References

- [LLM Request Capture](LLM-Request-Capture.md)
- [Outbound Secret Shielding](Outbound-Secret-Shielding.md)
- [Proxy-Driven Command Routing](Proxy-Driven-Command-Routing.md)
- [AHR Event Fusion](AHR-Event-Fusion.md)
- [Configuration](Configuration.md)
- [Extensions](Extensions.md)
- [Plugin Framework](Plugin-Framework.md)
- [Agent Messaging and Presence Adapters](Agent-Messaging-and-Presence-Adapters.md)
- [JSON-RPC 2.0](https://www.jsonrpc.org/specification)
- [Python embedding documentation](https://docs.python.org/3/extending/)
- [QuickJS](https://bellard.org/quickjs/)
- [Lua 5.4 reference manual](https://www.lua.org/manual/5.4/)
- [Wasmtime WebAssembly proposal status](https://docs.wasmtime.dev/stability-wasm-proposals.html)
- [Codex hooks](https://learn.chatgpt.com/docs/hooks)
- [Claude Code hooks](https://code.claude.com/docs/en/hooks)
- [Gemini CLI hooks](https://github.com/google-gemini/gemini-cli/blob/main/docs/hooks/reference.md)
- [Cursor hooks](https://prod.cursor.com/docs/hooks)
- [direnv manual](https://direnv.net/man/direnv.1.html)
- [OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)
- [OpenAI Responses create reference](https://developers.openai.com/api/reference/cli/resources/responses/methods/create)
- [OpenAI Codex agent loop](https://openai.com/index/unrolling-the-codex-agent-loop/)
- [Anthropic prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
- [Anthropic tool use with prompt caching](https://platform.claude.com/docs/en/agents-and-tools/tool-use/tool-use-with-prompt-caching)
- [Google Gemini context caching](https://ai.google.dev/gemini-api/docs/caching)
- [Google Gemini explicit context caching](https://ai.google.dev/gemini-api/docs/generate-content/caching)
- [xAI prompt caching](https://docs.x.ai/developers/advanced-api-usage/prompt-caching)
- [xAI cache routing](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/maximizing-cache-hits)
- [xAI cache accounting](https://docs.x.ai/developers/advanced-api-usage/prompt-caching/usage-and-pricing)
- [xAI stateful Responses](https://docs.x.ai/developers/model-capabilities/text/generate-text)
- [Metacraft Labs Reprobuild](https://github.com/metacraft-labs/reprobuild)
