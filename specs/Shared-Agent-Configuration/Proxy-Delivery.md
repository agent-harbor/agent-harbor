---
title: Shared Agent Configuration — Proxy Delivery
status: settled
last_updated: 2026-12-28
---

<!-- cspell:words agy Antigravity -->

# Proxy delivery

> ✓ Settled in design review on 2026-12-27, with "measure first"; the
> principles are the operator's statements of 2026-12-16
> ([SAC-AREQ7](README.md#sac-areq7-agent-harbor-supplies-through-its-proxy-only-what-the-agent-does-not-read-and-cannot-be-configured-to-read)
> to [SAC-AREQ10](README.md#sac-areq10-the-proxy-intervenes-only-in-llm-responses-and-delivers-files-as-read-tool-calls));
> Antigravity CLI's experiment-flag edit implemented (SAC-M16 phase 2b); the
> read injection not implemented yet: the workspace's `AGENTS.md` at session
> start on Anthropic Messages, Chat Completions and OpenAI Responses (and
> Gemini, whose writer stays off longer) is SAC-M16 phase 2c, and the nested
> `AGENTS.md` and path-scoped rule triggers are phase 2d. Once implemented, it
> is used only for an agent with a measured `proxy-read` record, and every
> writer stays off for a provider and model until a measured turn covers them.
> The read-injection code this page names (everything under
> `crates/llm-api-proxy/src/read_injection/`, `MEASURED_TURNS`, the record
> types `NativeForm::ProxyRead`, `ProxyReadForm`, `ProxyReadAllow` and
> `ConversationRule`, and the managed proxy's `agent_config_delivery` field)
> is the planned code of phase 2c; none of it exists yet.
> Part of [Shared Agent Configuration](README.md).

Agent Harbor's LLM API proxy delivers what an agent neither reads by itself
nor can be configured to read: the workspace's `AGENTS.md`, a nested
`AGENTS.md` once the agent works below it, and a path-scoped rule once the
agent touches a path its globs match. It does so in one way only: it edits
the model's **responses** before the agent receives them. It never rewrites a
request, never changes a response byte the agent has already received, and
never pastes a file's content into a response. A file reaches the model as
the agent's own tool result of a **read tool call** the proxy injected,
naming the file's real absolute path, so the path is part of the agent's
context and the model knows which file to edit if it decides to
(SAC-AREQ10).

This page states the principles. The per-agent and per-protocol data they
apply to (read-tool names, conversation identifiers, wire events, stop
reasons, flag names) lives in the code it names, chiefly the configuration
facet's records and the proxy's writers, each measured per agent version.

## Where proxy delivery ranks

Serves: SAC-AREQ7.

For each value, the chain of
[Instructions-and-Rules.md § `agents-md`](Instructions-and-Rules.md#agents-md)
and § Rules is, in order (this page counts four steps; that section splits
the configured step and the last resort in two each, so its proxy step is
step 4 and its last resort steps 5 and 6):

1. **Native**: the agent reads it by itself (the facet's `native` feature);
   Agent Harbor adds nothing.
2. **Configured**: Agent Harbor configures the agent to read it (a setting,
   an `@`-import, a rule file, a copy in the session-private instruction
   file) under the [delivery rules](README.md#delivery-where-translated-artifacts-go).
3. **Proxy**: the edits on this page, when a proxy relays the agent's model
   traffic and the agent's facet records the edit `supported`; for the read
   injection, also only when the launch knows the provider and model its
   conversations go to and a measured turn covers them
   ([The tool result comes back](#the-tool-result-comes-back)). A launch
   that cannot tell its provider and model does not plan the read injection.
4. **Last resort**, only for a launch with no proxy in the path, an agent
   whose proxy edit is not `supported`, or a read injection that step 3 does
   not plan: the system-prompt channel, then the
   first user turn (Instructions-and-Rules.md § Delivery, steps 2 and 3),
   reported `partial`.

A step is used only when every step above it is unavailable for that value
in that launch; the launch report names the step taken and why the ones
above were not.

## Start and lifecycle

Modelled on the first-response monitor bootstrap that starts
`ah agent notifications`
([Agent-Notification-Channel.md § Proxy first-response monitor bootstrap](../Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap)),
with the same placement and conversation rules and without its request-side
fold:

- **The spec.** `ah agent start` resolves a `ProxyDeliverySpec`
  (`crates/ah-domain-types/src/agent_config_delivery.rs`) from the
  translator's plan before the agent starts: the values whose chain reached
  step 3, each with its absolute path and trigger (session start, a
  directory, or workspace-relative globs), the agent's read-tool form from
  its capability record (below), the conversation rules of the agent's wire
  protocol, and the ledger path. A launch with no such value has no spec,
  and the proxy edits nothing.
- **Hand-over.** As for the bootstrap: the transparent-capture wrapper takes
  it as `llm-api-proxy raw-tls-mitm-launch --agent-config-delivery <spec>`,
  and the managed proxy (`ah agent start --llm-api-proxy-url`) as the
  `agent_config_delivery` field of `/prepare-session`, accepted only with an
  absolute ledger path named `synthesized-turns.jsonl`. The launcher prepares
  the managed proxy's session after the translator's plan exists, so the
  spec rides in that call. A spec that arrives over the network carries no
  event socket: the managed proxy's `/prepare-session` is not authenticated,
  so its session events are only logged.
- **Which sessions.** Exactly those whose model traffic passes a proxy: an
  `ah agent start` launch with request capture (the default) or a managed
  proxy ([LLM-Request-Capture.md § When capture runs](../LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs)).
  The launcher knows at launch whether one is in the path; without one the
  chain takes step 4 at planning time. Unlike the bootstrap, a one-shot
  launch is served: an injected read only adds one tool round to its loop.
  A managed proxy takes the spec but injects nothing for now: it chooses its
  provider after the read is planned, so no measured turn can name that
  provider yet ([The tool result comes back](#the-tool-result-comes-back)).
- **Which conversations.** Each conversation the proxy can identify is served
  separately, keyed by the agent's conversation id, and a sub-agent's own
  conversation by its sub-agent id where the agent sends one. Where each
  agent names them (a request header or a body field) is its `proxy-read`
  record's `ProxyReadForm::conversation`, which the launcher copies into the
  spec as its `ConversationRule`. Side requests that declare no tools
  (titles, quota probes) are never edited.
- **Order with the bootstrap.** On a session that is also bootstrapped, the
  bootstrap answers Request #1 as it does today; the first-response
  injection then fires on the first response the provider produces.
- **End.** The spec lives as long as the proxy's session; the per-conversation
  state is in memory and is rebuilt from each request's history (below), so
  a proxy restart loses nothing.

## The read injection

Serves: SAC-AREQ9, SAC-AREQ10.

### Triggers

The proxy reads each forwarded request (it changes none of it) and decides,
before the first byte of the provider's response reaches the agent, whether
that response carries an injection:

| Value                                            | Fires on the response to                                                                                                                              |
| ------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| the workspace's `AGENTS.md` (and its ancestors') | the conversation's first request that declares tools                                                                                                  |
| a nested `AGENTS.md` in directory `D`            | a request whose newest tool round touched a path under `D`: a read, edit, write, list or search whose path argument (per the tool map) lies below `D` |
| a path-scoped rule (`apply = "paths"`)           | a request whose newest tool round touched a workspace path its globs match                                                                            |

No row is implemented yet: the first is phase 2c, and the nested `AGENTS.md`
and path-scoped rule rows are phase 2d. Until phase 2d, a value with either trigger
is never due (the proxy knows it as an unknown trigger), a nested
`AGENTS.md` reaches the agent only through its own `nested` feature, and a
`paths` rule the agent's native form cannot carry is reported `unsupported`
([Instructions-and-Rules.md § Rules](Instructions-and-Rules.md#rules)).

A value is **present** in a conversation when its path is the path argument
of any read tool call in the request's history, injected (reserved id
prefix, below) or the model's own, or when the agent's own load of it is in
the history (the load marker the agent's `proxy-read` record names). A
present value is never injected again: one injection per file per
conversation, decided by a pure function of the request, so it survives a
proxy restart. After the agent compacts its history the value is no longer
present and is injected again on its next trigger, which is wanted: the
instructions must survive compaction. An in-memory latch per conversation
and file keeps two concurrent requests from injecting the same file twice.
It is held while an injecting response is in flight and released whatever
the outcome, so a failed injection fires again on the next trigger. A
request the agent built before it received the injected turn can still
inject that file once more, which costs one duplicate read. The decision is
`decide` and the latch `ReadLatch`, in
`crates/llm-api-proxy/src/read_injection/mod.rs`.

### The edited response

An injecting response **replaces** the model's own turn: the model chose its
text and tool calls without the file, so the agent must read the file before
acting on them.

- **Kept**: the provider's reasoning, unmodified and in place, with any
  signature or encrypted content it carries; the usage figures and the
  response's ids. A kept reasoning block whose position index shifts because
  a withheld block before it was dropped is renumbered, its content and
  signature unchanged.
- **Withheld**: the model's text and tool calls of that response. They are
  recorded in the ledger (below) and never delivered; the model, now holding
  the file, produces its turn again on the next request.
- **Added**: one read tool call per file due, in the order root, then nested
  by depth, then rules by name, after the kept reasoning, with ids under a
  reserved prefix (`READ_INJECTION_ID_PREFIX`, in the protocol's own id form
  where it has one, such as `ANTHROPIC_READ_INJECTION_ID_PREFIX`; both in
  `crates/ah-domain-types/src/agent_config_delivery.rs`). No text is added:
  text the model never wrote would read as its own. A request that asks the
  model for at most one tool call per turn (`parallel_tool_calls: false` on
  Chat Completions and Responses,
  `tool_choice.disable_parallel_tool_use: true` on Anthropic Messages) gets
  only the first file due; the next
  request, which carries that file's result, finds the others still due, so
  they follow one per turn.
- **Stop reason**: the protocol's tool-call stop. It replaces only an
  ordinary end of turn: the model finished, called tools, or reached a
  length limit or a stop sequence. A response that ends otherwise, such as
  a refusal, a pause or a content filter, is relayed unchanged as a shape
  the writer does not know.

The decision is made at request time, so a streamed response is edited as it
streams. Events pass through as they arrive until the first one that must be
withheld (the model's text or a tool call). From then on every event is held,
so a response the writer gives up on is relayed in its original order. When
the provider's stream ends, the held reasoning is emitted in its order, and
then the injected calls and the stop. A response the proxy cannot parse in
the expected shape is relayed unchanged and the injection is retried on the
conversation's next trigger, never by changing a response already delivered.

Each wire protocol has its own writer, which knows where the protocol carries
reasoning, which events or parts an injected call takes, and which stops are
ordinary: `writer::ResponseEditor` in
`crates/llm-api-proxy/src/read_injection/writer.rs` (the ordinary stops are
`ANTHROPIC_REPLACEABLE_STOPS` and `CHAT_REPLACEABLE_FINISHES`, the withheld
fields `CHAT_WITHHELD_FIELDS`), and `ReadWire::of` names the protocols that
have one. A protocol with no writer, including an RPC or socket protocol the
proxy does not parse, is `unsupported`: its responses are relayed unchanged
(`ReadDecision::WireNotImplemented`), and its values take step 4. A protocol
that requires a signature on a function call the model did not produce gets
the placeholder signature its provider documents for such calls, and its
writer is enabled only after the measurement in
[The tool result comes back](#the-tool-result-comes-back).

**OpenAI Responses** (`POST …/responses`, SSE or JSON;
<https://developers.openai.com/api/reference/resources/responses/streaming-events>,
<https://developers.openai.com/api/docs/guides/function-calling>,
<https://developers.openai.com/api/docs/guides/reasoning>, retrieved
2026-12-23):

- Only a **stateless** request is edited: `store` is `false` and there is
  no `previous_response_id` and no `conversation`. Otherwise the provider
  keeps the response it sent, the model's withheld items included, and the
  next request would continue from that stored turn rather than the one the
  agent received; such a response is relayed unchanged, a `warn` event names
  the value as not delivered through the proxy in that conversation, and the
  value is not injected there.
- **Kept:** every `reasoning` output item, with its `encrypted_content`, and
  its events (`response.output_item.added`/`.done` of the item, the
  `response.reasoning_summary_*` and reasoning content events);
  `response.created` and `response.in_progress`; the usage and the
  response's `id`.
- **Withheld:** every `message` and `function_call` output item and the
  events that build them (`response.content_part.*`,
  `response.output_text.*`, `response.function_call_arguments.*`, the
  items' `response.output_item.added`/`.done`). A refusal is not withheld:
  a response with a `response.refusal.*` event or a `refusal` content part
  is relayed unchanged, as every turn that is not an ordinary one is.
- **Added**, after the kept items, for each call: `response.output_item.added`
  with the `function_call` item (`arguments` empty, `status`
  `in_progress`), one `response.function_call_arguments.delta` with the
  whole arguments text, `response.function_call_arguments.done`, and
  `response.output_item.done` with the complete item (`status`
  `completed`). Its `call_id` is under `READ_INJECTION_ID_PREFIX`, and its
  item `id` is `fc_` followed by the `call_id`.
- **Stop:** the terminal `response.completed`, with the response's `output`
  holding the kept items and the injected calls and `status` `completed`.
  It replaces only `response.completed` and a `response.incomplete` whose
  `incomplete_details.reason` is `max_output_tokens`; any other
  `response.incomplete` (`content_filter`, …), `response.failed` and an
  `error` event are relayed unchanged.
- **Numbering:** the released events' `sequence_number`s, and the
  `output_index` of every kept and added item, are renumbered to stay
  contiguous from the first held event, as a kept Anthropic block is. The
  documentation says only that `sequence_number` is "the sequence number of
  this event"; contiguity is assumed, and checked by the measured turn
  against the real provider.
- A JSON response gets the same edit of its `output` array and `status`.

**Gemini `generateContent` / `streamGenerateContent`** (SSE with
`alt=sse`, or JSON; plain, or in the Code Assist envelope with the response
in `response`;
<https://aistudio.google.com/docs/thought-signatures.md?generate-content=true>,
<https://aistudio.google.com/docs/function-calling.md?generate-content=true>,
<https://aistudio.google.com/api-reference/generate-content>, retrieved
2026-12-23):

- Only a response with one candidate is edited; a stream without `alt=sse`
  (a JSON array) is relayed unchanged.
- **Kept:** each part with `thought: true`, with its `thoughtSignature`, in
  place; `usageMetadata`, `responseId` and `modelVersion`.
- **Withheld:** every other part (model text, `functionCall`, …). A
  `thoughtSignature` on a withheld part is withheld with it and recorded in
  the ledger: Google documents that a signature goes back "inside its
  original Part" and must not be merged into another, and on Gemini 3 and
  later the model's signature sits on its first `functionCall` part (or,
  without one, on its last part), which the edit withholds.
- **Added:** one `functionCall` part per call (`name`, `args`, and `id`
  under `READ_INJECTION_ID_PREFIX`), the first carrying the placeholder
  signature Google documents for a call the model did not generate,
  `thoughtSignature: "skip_thought_signature_validator"`. Without a
  signature on the first call of a step, Gemini 3 and later reject the next
  request with HTTP 400.
- **Stop:** the final chunk's `finishReason` is `STOP`. It replaces only
  `STOP` and `MAX_TOKENS`; any other reason (`SAFETY`, `RECITATION`,
  `MALFORMED_FUNCTION_CALL`, …) is relayed unchanged. The documentation
  names no reason for a turn that ends in a function call, so `STOP` is
  assumed and checked by the measured turn against the real provider.
- The model's reasoning continuity for that turn is lost with the withheld
  signature; the documentation says omitting a non-function-call signature
  may degrade reasoning but does not fail the request.

### The tool map

The read call is the agent's own read tool, in the form its version declares:
a per-agent, per-version record in the configuration facet (`proxy-read`,
`PROXY_READ`;
[Agent-Capability-Model.md § Configuration Facet](../Agent-Capability-Model.md#configuration-facet)).
Its form, `NativeForm::ProxyRead` (`ProxyReadForm` in
`crates/ah-scenario-format/src/agent_question/config_facet.rs`), holds the
tool name, its path argument and how the path is written into it, any other
required arguments, the tools whose path arguments count as a touch, the
agent's own load marker, how the agent names a conversation, and how it
takes a session-only allow rule for the injected paths
([Permissions](#permissions)). An agent with
no dedicated read tool may have a shell tool running a read command as its
form. Each record is measured against the stand-in before it leaves
`unverified`. The stand-in's per-agent tool mapping
(`ToolProfiles::map_tool_call`,
`crates/llm-api-proxy/src/scenario/tool_profiles.rs`) is where a read form is
first exercised, and an agent that does not execute the read the stand-in
sends keeps an `unverified` record. The proxy injects a call only when the
request declares that tool with a schema the record matches; otherwise
nothing is injected in that conversation, and a `warn` event names the value
as not delivered through the proxy there.

### The tool result comes back

The agent runs the injected call like any other and sends its result in the
next request. The proxy forwards that request unchanged: the provider sees
the assistant turn the agent received (the kept reasoning and the injected
calls) and the agent's tool results, as for any tool round. No fold is
applied. Before the edit is enabled for a provider and model, a measured
turn against that real provider proves the provider accepts such a turn (the
stand-in measures only the agent's side, its `proxy-read` record): one whose signed or
encrypted reasoning is followed by a call the model did not emit, and, where
the protocol requires a signature on a function call, one carrying the
placeholder signature.

The proxy holds that rule as a list of measured turns (`MEASURED_TURNS`,
`crates/llm-api-proxy/src/read_injection/mod.rs`), each a wire, the host of
the upstream that answers the request (after the capture's routing, not the
host the agent asked for) and the start of the model names the measurement
covers. The model is part of the key because a provider judges the turn by
the model family's reasoning format; a prefix keeps a dated snapshot name
inside its family. A request is planned only when an entry covers its wire,
upstream and model. Otherwise its response is relayed as the provider sends
it, and a `warn` event names the value as not delivered through the proxy in
that conversation. The list is empty until a provider is measured; each
entry is a reviewed change that cites its measurement. A launch adds no
entry of a real provider: only a test harness that runs the stand-in adds
the stand-in's own entries (`ReadInjection::stand_in_turns`), and the spec
refuses any whose upstream is not a loopback host or whose wire this proxy
does not write. A loopback upstream is not proof of a stand-in (a local
gateway may forward to a real provider), so the launcher never sets the
field; only a harness does. The managed proxy chooses its provider after the
plan is made, so no entry can name it yet, and it plans no injection until
the plan can see the chosen provider.

### Permissions

The injected read must not stop at an approval prompt Agent Harbor caused.

- The launcher passes the agent an allow rule for exactly the injected paths
  where the agent takes one for the session only (through its process
  settings, as the bootstrap passes its command's rule), never written into
  a settings file. The record's form says how the agent takes it
  (`ProxyReadForm::session_allow`, a `ProxyReadAllow`):
  - `NotNeeded`: the record's measurement shows the agent reads the injected
    paths without asking under the launch's posture; no rule is passed.
  - `ClaudeSettingsRead` (Claude Code): one `--settings` document whose
    `permissions.allow` holds `<tool>(//<path>)` for each injected file, the
    path absolute and written after a double slash. Claude Code reads a file
    rule's path as a gitignore pattern, and only `//` marks a path from the
    filesystem root: a single leading `/` anchors at the settings source,
    which for command-line and inline settings is the session's primary
    working directory, so `Read(/home/u/repo/AGENTS.md)` would name
    `<working directory>/home/u/repo/AGENTS.md`. On Windows the drive is
    written as Claude Code normalises it (`C:\repo\AGENTS.md` becomes
    `//c/repo/AGENTS.md`). Source:
    <https://code.claude.com/docs/en/permissions#how-path-patterns-match>,
    retrieved 2026-12-23. A file inside the session's working directories
    is readable without a rule; the rule matters for a file above the start
    directory, such as the root `AGENTS.md` of a launch started in a
    subdirectory, and is passed for every injected file alike.
- A path the rule cannot name exactly gets no rule, and its value takes
  step 4 with the reason in the launch report: a path that is not absolute
  or not UTF-8, a UNC or other non-drive Windows prefix, a `.` or `..`
  component, a control character, or a component holding a gitignore
  pattern character (`*`, `?`, `[`, `]`, `\`), starting with `!` or `#`,
  ending in a space, or holding an unmatched or out-of-order `(` or `)`.
  Parentheses are written as they are, but the rule is itself
  `Read(//<path>)` and its parser is not documented, so a stray `)` could
  end the path early and approve
  a parent directory. Claude Code's documentation gives no escape for these
  characters in a permission rule (it says only that an allow rule whose
  path is not a usable gitignore pattern approves nothing), so a rule
  written with one could approve more than the injected file, or nothing.
  A deny or ask rule the operator configured still takes precedence over
  the passed allow rule (deny, then ask, then allow, across every settings
  source and the command line); a read it refuses comes back as a refused tool
  result, below.
- A rule file lives in the session directory
  (`$AH_HOME/agent-config/sessions/<unique>/rules/`); for an agent whose read
  of a path outside the workspace would ask and that takes no such rule, the
  file goes to a delivery-rule-3 location in the workspace instead
  (untracked, excluded for the session, removed at teardown).
- Where the launch's approval posture
  ([Permissions.md](Permissions.md), the launcher's unattended flag) would
  still ask for the read, the facet records `proxy-read` `partial(asks)` and
  the value takes step 4.
- A read the agent denies anyway comes back as a refused tool result. The
  proxy recognises it where the protocol marks a tool result as an error
  (`errored_injected_reads`), and cannot where the protocol has no such
  mark. It sends a `warn` session event and does not inject that file again
  in that conversation; the denial needs no ledger record, since the proxy
  delivered nothing new.

### Failure modes

| Failure                                                      | Behaviour                                                                                                                                                      |
| ------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| provider error response, or a stream cut before its end      | relayed as it is; nothing injected; the next trigger fires again                                                                                               |
| a response shape the writer does not know                    | relayed unchanged; event "not recognised"; the conversation's later triggers still fire                                                                        |
| the request does not declare the mapped read tool            | no injection in that conversation; a `warn` event names the value as not delivered through the proxy                                                           |
| the provider refuses the next request over the injected turn | the session's edit is switched off, an error event names the refusal and tells the user to start a new conversation; the upkeep re-measures the record (below) |
| the file is gone or unreadable when the agent runs the read  | the agent's own error result goes upstream; the value is present (read attempted) and not retried                                                              |
| the ledger cannot be written                                 | nothing injected (as for the bootstrap: an unrecorded edit is never delivered)                                                                                 |

**A provider that refuses an injected turn.** The request that carries the
agent's results of injected calls is the first one in which the provider
sees a turn the model did not emit: the kept reasoning followed by the
injected calls. The proxy judges that request, and only that one:

- The **carrying request** is a request whose history holds a tool result
  (Anthropic Messages: a `tool_result` block's `tool_use_id`; Chat
  Completions: a `tool` message's `tool_call_id`; OpenAI Responses: a
  `function_call_output` input item's `call_id`; Gemini: a
  `functionResponse` part's `id`) for a call this proxy
  injected and recorded in this session's ledger, and that no earlier
  request has been judged for. Every later request of that conversation
  replays the same calls, so it is not judged again: a later failure has
  other causes.
- Its upstream response **status** decides:
  - `2xx`: accepted. Those calls are judged, and an `info` event says the
    provider took the injected turn (once per conversation).
  - `400` or `422`: refused. The provider rejected the request's shape, and
    the injected turn is the change the proxy made to it. The calls are
    judged, the session's read-injection edit is **switched off**: no read
    is injected again in this session, in any conversation, and responses
    are relayed as the provider sends them. One `error` event names the
    status, the conversation and the calls. Values not yet delivered do not
    reach the agent through the proxy for the rest of the session. The
    refused conversation's own history keeps the injected turn, because the
    proxy never rewrites a request, so its later requests replay that turn
    and the provider may refuse them too. The switch-off cannot repair that
    conversation, so the event also tells the user to start a new
    conversation, or clear the refused one, to go on. A `400` or `422` with
    another cause, such as a request over the model's context limit, counts
    as a refusal too: the proxy does not read error bodies, whose texts are
    provider-specific and unmeasured, so the event says that the status can
    have another cause rather than blaming the injected turn outright.
  - any other status (`401`, `403`, `429`, `5xx`, …) or no response:
    inconclusive. The calls stay not judged yet, so the conversation's next
    request is the carrying one again.
- A call injected before the proxy restarted is not in this session's
  ledger as the proxy holds it, so a request carrying only such calls is not
  judged (no switch-off without an edit this proxy made).
- The switch-off covers the read injection only; the Antigravity CLI flag
  edit is a separate edit and is not affected. A session's edit, once off,
  stays off until the session ends; the upkeep then re-measures the record
  ([The tool result comes back](#the-tool-result-comes-back)).

### Ledger, report and events

- Every injected response is recorded before delivery in
  `synthesized-turns.jsonl` in the session's request-capture directory, in
  the bootstrap's `agent-harbor.synthesized-turn.v1` format with
  `kind: read-injection`: the delivered bytes and their SHA-256, the
  provider's original response, the withheld text and calls, and each
  injected call's id, tool and path. Every response the proxy holds for an
  injection carries `x-agent-harbor-synthesized: read-injection`. A streamed
  response's head leaves before the outcome is known, so the header marks a
  response under the edit, and the ledger records whether the injection was
  made. The managed proxy, once it injects (above, Which sessions), edits a
  whole body before it answers, so it sets the header only on a response it
  injected into.
- The launch report, written before the agent starts, lists each value whose
  chain reached step 3 as `delivered` with the planned route ("proxy: read
  injected on <trigger> through `<tool>`"), and a value that took step 4 as
  `partial` with the reason.
- Each injection, refusal, skip and failure is a session event: a `log`
  event with tool execution id `ah-agent-config-proxy`, naming the
  conversation, file, trigger and outcome. It is `info` for an injection and
  for a skip that leaves the value to a later trigger, and `warn` when the
  value may not reach the agent in that conversation: a missing read tool, a
  refused read, a ledger failure, a wire protocol with no injection writer,
  an upstream or model no measured turn covers, or a value whose trigger
  this proxy does not know. A provider refusal of an
  injected turn is `error`: it switches the session's edit off, so it bears
  on every conversation (§ Failure modes).
- The session's expected tool events follow what the agent received: an
  injecting response's expected events are the injected read calls, never
  the withheld calls of the model. Usage, spend and the recorded call keep
  the provider's response.

### Testing against the stand-in

The SAC-M16 harness (`crates/ah-cli/tests/agent_config_sac_m16.rs`) runs a
real agent with its proxy-delivery spec handed to the capture wrapper
directly and the agent's own load and configuring steps off. This is also
how a `proxy-read` record is measured: no record is `supported` before that
measurement, so no launch plans step 3 for it until then. The planner's
choice of step 3 is tested separately, with a measured record supplied by
the test. The harness checks the capture:

- (phase 2c) the root `AGENTS.md` marker reaches the model as the tool result of a call
  with the reserved prefix in the conversation's second request, and the
  stand-in's first response reached the agent with that call and without its
  own text;
- (phase 2d) after the stand-in's read of a file under `pkg/`, a call
  reading `pkg/AGENTS.md` is injected once, and its marker arrives as a tool
  result; a second touch injects nothing;
- (phase 2d) a rule with `paths = ["pkg/**"]` is read after a touch of
  `pkg/notes.txt` and not after a touch of `src/lib.rs`;
- (phase 2c) every request the stand-in received equals the one the agent sent, and
  every response byte the agent received before the first withheld event is
  one the stand-in sent. The harness compares requests as JSON, because the
  stand-in logs parsed bodies; byte identity of the forwarded request is
  proven at the proxy, by a test that drives the MITM over real sockets on
  HTTP/1.1 and HTTP/2;
- (phase 2c) negative control: the same run with proxy delivery off sends no marker.

## Antigravity CLI's experiment flag

Serves: SAC-AREQ8 (on 2026-12-16 the operator chose "Approve the proxy
flag", in a question that named Google's terms); settled in design review
on 2026-12-27; implemented by SAC-M16 phase 2b (`edit_answer` and
`AgentConfigDelivery` in `crates/llm-api-proxy/src/agent_config_delivery.rs`,
the launch's `ProxyDeliverySpec` in
`crates/ah-domain-types/src/agent_config_delivery.rs`).

Antigravity CLI loads its rules and instruction files only when its
`listExperiments` answer turns on one experiment flag:
`ANTIGRAVITY_RULE_FLAG` (`crates/ah-domain-types/src/agent_config_delivery.rs`),
whose doc comment names the files it gates and the agent version it was
measured on. The stand-in's answer is
[Scenario-Format.md § Antigravity CLI's experiment flags](../Scenario-Format.md#antigravity-clis-experiment-flags).
The edit is a response edit, within SAC-AREQ10.

- **When.** The proxy turns the flag on in the `listExperiments` answer it
  relays to agy when the launch delivers something agy reads only under it:
  `agents-md` (the default), an `instructions` value or a rule. A launch with
  `agents-md = false` and neither of the others relays the answer unchanged.
- **Where the proxy is in the path.** The Cloud Code hosts that serve
  `listExperiments` (`CLOUD_CODE_HOSTS`) are intercepted hosts of agy's
  provider model (`AgentSoftware::AntiGravity`, not forward-only), so the
  capture terminates TLS for the call. The edit runs in every proxy mode that
  relays agy's Cloud Code traffic, and not where none does
  (`--no-monitoring`, `AH_REQUEST_CAPTURE=0`, a nested launch whose outer
  capture does not route agy's hosts, a managed proxy
  (`--llm-api-proxy-url`), which serves only the base-URL protocols and so
  never sees `listExperiments`). The launch's own transparent-capture
  wrapper is therefore the one hand-over: it takes the spec as
  `--agent-config-delivery`, and the spec names the session's task manager
  socket, where the session events go.
- **The edit.** The proxy turns the flag on in the answer, appending it when
  the answer lacks it, and changes, adds or removes no other experiment id or
  flag; an answer that already has it on is relayed byte for byte. An edited
  body is re-serialized and sent without content coding, with its length
  recomputed. An answer the proxy cannot read whole in the known shape (a
  non-2xx status, a body that is not JSON, a flag list of another shape, the
  flag named more than once or given a non-boolean value) is relayed
  unchanged. The answer's wire shape and each case are `edit_answer`'s (the
  module doc of `crates/llm-api-proxy/src/agent_config_delivery.rs`). The
  ledger records Google's answer and the edit (`kind: experiment-flag`)
  before the edit is delivered; an edit the ledger cannot record is not
  delivered.
- **Report.** The `agents-md`, rules and instructions lines for agy are
  `delivered`, naming the proxy's flag edit as the planned route
  (`EXPERIMENT_FLAG_ROUTE`, `crates/ah-agents/src/agent_config/agents_md.rs`).
  Each `listExperiments` call is a session event naming its outcome
  (`FlagOutcome`): `info` when the proxy turned the flag on or found it
  already on, `warn` when it relayed an answer it did not recognise, naming
  why and that `AGENTS.md` and rules may not load. Without a proxy in the
  path the rules and instructions lines are `partial`, naming the condition
  (`EXPERIMENT_FLAG_LOSS`); the `agents-md` line takes the first user turn
  (step 6 of
  [Instructions-and-Rules.md § `agents-md`](Instructions-and-Rules.md#agents-md)),
  `partial`, naming the same condition.
- **Failure modes.** The answer's shape changes or the call is renamed in an
  agy release: nothing is edited; a session whose first
  `streamGenerateContent` request passes with no recognised `listExperiments`
  exchange gets a warning event, and the capability model's upkeep
  re-measures the flag on every agy release. Google answering the flag on:
  no edit.
- **Persistence.** An edited answer must not outlive its session. Agy keeps
  no copy of the answer in its home: in a managed home an edited session
  left, a later session whose answer has the flag off and is not edited
  loads no `AGENTS.md` (the `native-rule-flag-off-after-edit` row of
  `EXPECTED` in `crates/ah-cli/tests/agent_config_sac_m16.rs`). So nothing is
  removed at teardown. An agy release that starts keeping the answer fails
  that row when it is re-measured.
- **Security.** The proxy changes one named flag in an answer from Google to
  the user's own agent and no credential. The flag makes agy load
  customization it ships support for, including the repository's own
  `AGENTS.md` and `.agents/rules/`, which every other agent reads too. It is
  not a security-critical value and asks no consent.
- **Test.** The stand-in answers `listExperiments` with the flag off
  (`llm-api-proxy test-server --antigravity-experiment-flag <flag>=false`,
  `<flag>` being `ANTIGRAVITY_RULE_FLAG`). With the edit, agy's first
  `streamGenerateContent` request carries the workspace `AGENTS.md` marker
  and the ledger shows the edited answer; with the edit off (the negative
  control) the marker is absent, as SAC-M16's measurement observed
  (`agy native-rule-flag-off`). Unit tests of the edit: false to true, absent
  appended, true untouched byte for byte, other flags and ids preserved, a
  gzip-coded body, a non-JSON body and an unknown shape relayed unchanged.
