# Prompt Caching Across Providers and Agents

<!-- cspell:words llms -->

> **Status:** Survey, fetched 2026-10-09; provider sections and the lifetime table
> rechecked 2026-10-13. Provider terms and agent prompt layouts change between
> releases; every claim names its source so it can be rechecked.
> Claims marked _(unverified)_ could not be confirmed against a current primary
> source.

## Why this matters

[Persistent agents](../Persistent-Agents.md) are affordable only if their forks
and repeated questions read a cached prompt prefix instead of rewriting it. Whether
that happens depends on two things outside Agent Harbor's control: how each
provider caches, and what each agent puts at the front of its requests. This
document records both, and lists what breaks prefix identity, so that
[cost and cache accounting](../LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)
can explain a miss and the per-agent fork tests can be kept honest. The
[lifetime table](#cache-lifetime-by-surface) tells
[Inbox Prioritization](../Inbox-Prioritization.md) how long each session's cache
stays warm and what letting it go cold costs.

## Providers

### Anthropic Messages API

Source: <https://platform.claude.com/docs/en/build-with-claude/prompt-caching>.

- Explicit breakpoints: at most **4** `cache_control` markers per request (a
  top-level automatic `cache_control` uses one slot).
- Matching is an exact prefix in the order **tools → system → messages**. Changing
  tool definitions invalidates everything; changing thinking, effort, speed or
  web-search settings invalidates the system and/or message caches.
- Lookup at a breakpoint checks earlier block boundaries only about **20 blocks**
  back for a previous entry.
- Minimum cacheable prefix depends on the model: 512 tokens on every 5.x model,
  up to 4096 on older ones. A shorter prefix silently does not cache.
- Lifetime: **5 minutes** by default, refreshed at no cost on each hit; `"ttl": "1h"`
  optional. Longer-TTL breakpoints must precede shorter ones. The lifetime is counted
  from the **start** of the request that last read or wrote the entry, so a long
  streamed response uses up part of it.
- Price relative to base input: 5-minute write **1.25×**, 1-hour write **2×**, read
  **0.1×**; reads are **0.05×** on Opus 5.5 and Sonnet 5.5 and **0.025×** on Fable 5.1
  and Mythos 5.1 (<https://platform.claude.com/docs/en/about-claude/pricing>).
- Usage splits writes by lifetime tier but not reads, so a pure hit does not reveal
  which tier the entry has.
- Usage: `cache_creation_input_tokens`, `cache_read_input_tokens`,
  `cache_creation.ephemeral_5m_input_tokens`, `cache_creation.ephemeral_1h_input_tokens`;
  `input_tokens` counts only the tokens after the last breakpoint.
- Isolation: per workspace on the Claude API; per organization on Bedrock and
  Vertex. Never shared across organizations.
- Subscriptions (Claude Pro/Max through Claude Code) use the same cache and return
  the same usage fields (<https://code.claude.com/docs/en/prompt-caching>).

### OpenAI

Source: <https://developers.openai.com/api/docs/guides/prompt-caching>.

- Caching is automatic above a minimum prompt length (1,024 tokens on current
  models).
- GPT-5.6 and later: lifetime set by `prompt_cache_options.ttl`, whose only value is
  `"30m"`, measured from the last write or reuse and documented as a minimum ("may
  retain it longer"); writes **1.25×**, reads **0.1×** (**0.05×** on GPT-6.1 Sol).
  Routing is automatic: `prompt_cache_key` is no longer needed for hits and serves to
  separate cache accounting.
- Earlier models: `prompt_cache_retention`, now **deprecated**, takes `"in_memory"`
  (5 to 10 minutes of inactivity, at most an hour) or `"24h"` (typically about 30
  minutes, at most 24 hours); writes free. GPT-5.5 accepts only `"24h"`; an
  organization without Zero Data Retention defaults to `"24h"` on every model that
  supports it. `prompt_cache_key` is a routing hint.
- Usage: Responses `usage.input_tokens_details.cached_tokens` and `cache_write_tokens`;
  Chat Completions `usage.prompt_tokens_details.cached_tokens` and
  `cache_write_tokens` (openai-python `src/openai/types/completion_usage.py`).
- Never shared across organizations. ChatGPT-plan traffic through Codex returns
  `cached_tokens` but reports `cache_write_tokens: 0` even on writes
  ([OpenAI Active-Proxy evidence](../../docs/research/Active-Proxy/OpenAI.md)); the
  plan backend's retention is undocumented, and Codex credits charge no cache write
  (<https://learn.chatgpt.com/docs/pricing>).

### Google Gemini

Sources: <https://ai.google.dev/gemini-api/docs/caching>,
<https://ai.google.dev/gemini-api/docs/pricing>.

- Implicit caching is on by default for 2.5 and later models; minimum 2,048–4,096
  tokens by model (6,144 for implicit hits on some 3.x models on Vertex). Usage:
  `cachedContentTokenCount`. Google publishes **no lifetime** for implicit caching.
- Explicit `CachedContent` carries an hourly storage price per million tokens;
  cached input is 10% of base input on 2.5 and later. The TTL defaults to one hour,
  is set by the client, and is not extended by reads; the cache object reports its
  `expireTime`
  (<https://ai.google.dev/gemini-api/docs/generate-content/caching>).

### xAI

Sources: <https://docs.x.ai/developers/advanced-api-usage/prompt-caching/>,
<https://docs.x.ai/developers/pricing> (both 2026-10-16).

- Automatic prefix caching, "stored per-server": `x-grok-conv-id` (Chat) or
  `prompt_cache_key` (Responses) routes one conversation to one server. No TTL is
  stated; entries "can be evicted at any time".
- Usage: `usage.prompt_tokens_details.cached_tokens` (Chat),
  `usage.input_tokens_details.cached_tokens` (Responses); no write field, no write
  surcharge. Cached input has its own per-model price (0.15–0.25× input).

## Cache Lifetime by Surface

What a session pays for its next turn depends on whether its cached prefix is still
alive when the turn starts. This table gives, for every surface an Agent Harbor
session can run on, how long the prefix stays usable after the last request, what a
cold resume costs relative to a warm one, and how an observer can tell.
[Inbox Prioritization](../Inbox-Prioritization.md#cache-warmth) consumes it. The
evidence, with a source for every row, is in the
[prompt-cache lifetime dossiers](../../docs/research/Prompt-Cache-Lifetimes/README.md)
(researched 2026-10-13, documentation and source only).

Costs are multiples of the model's base input price for the whole prefix: the cold
figure is a full rewrite (base input plus any write surcharge), the warm figure a
full read. "Sliding" means each request that reads the prefix restarts its lifetime.
Unless a row says otherwise, the lifetime runs from the **start** of the last
request, because the provider refreshes the entry when it processes the prompt.

The **timer class** says how far a deadline can be trusted:

- **exact** — the lifetime is documented, or the provider reports the expiry; the
  deadline is computed.
- **estimated** — a typical or minimum lifetime is documented, or one follows from
  documented rules; the deadline is shown as approximate.
- **learned** — no lifetime is published; start from a default and fit it from
  observed hits against idle gaps.
- **capacity** — entries are evicted when space runs out, not after a time.
- **neutral** — what the user pays does not depend on timing (request, task or seat
  billing); only latency differs.

| Surface                                                         | Lifetime, and who sets it                                                                                                                         | Cold / warm                                      | Class                           |
| --------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ | ------------------------------- |
| Claude API; Claude on Bedrock and Vertex                        | 5 min (default) or 1 h, per breakpoint, by the client; sliding                                                                                    | 1.25× (5 min) or 2× (1 h) / 0.1× (0.05×, 0.025×) | exact                           |
| Claude Code, subscription within plan                           | Main conversation 1 h; subagents, forks, workflows and compaction 5 min; overridable by environment or settings                                   | 2× / read rate, in plan usage                    | exact                           |
| Claude Code, API key, cloud provider, or plan usage credits     | 5 min unless the user opts into 1 h                                                                                                               | 1.25× / read rate                                | exact                           |
| OpenAI API and Azure, GPT-5.6 and later                         | At least 30 min from the last write or reuse; provider-set                                                                                        | 1.25× / 0.1× (0.05× on GPT-6.1 Sol)              | exact (a floor)                 |
| OpenAI API, older models with `24h` retention                   | Typically about 30 min, at most 24 h                                                                                                              | 1× / 0.1× (gpt-4.1: 0.25×)                       | estimated                       |
| OpenAI `in_memory` retention; Azure GPT-5.4 and older (default) | 5 to 10 min of inactivity, at most 1 h                                                                                                            | 1× / 0.1–0.5×                                    | estimated                       |
| Codex on a ChatGPT plan                                         | Undocumented; observed 3 to 6 min, not the API's 30 (2026-10-14, gpt-6-luna); routing to the holding machine is best-effort                       | 1× / 0.1× in credits (0.05× on GPT-6.1 Sol)      | learned                         |
| xAI                                                             | Undocumented; entries "can be evicted at any time"; `x-grok-conv-id` or `prompt_cache_key` routes to the holding server                           | 1× / 0.15–0.25×                                  | learned                         |
| Groq (gpt-oss models only)                                      | 2 h without use                                                                                                                                   | 1× / 0.5×                                        | exact                           |
| Gemini API and Vertex, implicit caching                         | Undocumented ("a few minutes" per a Google DeepMind engineer)                                                                                     | 1× / 0.1×                                        | learned                         |
| Gemini API and Vertex, explicit `CachedContent`                 | Client TTL (default 1 h); fixed, not extended by reads; reported as `expireTime`                                                                  | 1× plus hourly storage / 0.1×                    | exact                           |
| Antigravity, Gemini models                                      | Quota is drawn down at API-price ratios that include cache reads, but Gemini Flash requests almost never hit (1 of 19 in a 2026-10-14 experiment) | about 10× in quota (assumed)                     | learned (cold so far)           |
| Antigravity, Claude models                                      | As the Claude API; resumes hit                                                                                                                    | as Claude                                        | learned                         |
| Gemini CLI on a Google login; Jules                             | Quota counts requests or tasks                                                                                                                    | —                                                | neutral                         |
| DeepSeek                                                        | Cleared "within a few hours to a few days" of disuse                                                                                              | 1× / 0.02–0.033×                                 | estimated (hours)               |
| Alibaba Model Studio, explicit `cache_control` (Qwen Code)      | 5 min, sliding                                                                                                                                    | 1.25× / 0.1×                                     | exact                           |
| Alibaba Model Studio, implicit                                  | No fixed period                                                                                                                                   | 1× / 0.2×                                        | learned                         |
| Alibaba Coding Plan                                             | Quota counts model calls                                                                                                                          | —                                                | neutral                         |
| Kimi K3                                                         | 5 min (default) or 1 h, chosen by the client and locked at first write; sliding                                                                   | 1× (5 min) or 2× (1 h) / 0.1×                    | exact                           |
| Kimi K2; Kimi Code plans                                        | Undocumented                                                                                                                                      | about 6× (K2 API); plan discount unknown         | learned                         |
| Z.ai GLM API and credit plans                                   | Undocumented                                                                                                                                      | about 5× (API), about 4× (credits)               | learned                         |
| Z.ai legacy prompt plans                                        | Quota counts prompts                                                                                                                              | —                                                | neutral                         |
| MiniMax, explicit `cache_control`                               | 5 min, sliding                                                                                                                                    | 1.25× / 0.1–0.2×                                 | exact                           |
| MiniMax, passive caching                                        | "Adjusted based on system load"                                                                                                                   | 1× / 0.2×                                        | learned                         |
| Mistral                                                         | Undocumented                                                                                                                                      | 1× / 0.1×                                        | learned                         |
| OpenRouter                                                      | The upstream's lifetime, capped at 10 min of inactivity when several upstreams serve the model and `provider.order` is unset                      | the upstream's                                   | estimated (as upstream, capped) |
| GitHub Copilot, AI credits                                      | 1 h of inactivity (24 h for OpenAI models); GitHub-set                                                                                            | about 25× on Claude models                       | exact                           |
| GitHub Copilot, legacy premium requests                         | Quota counts prompts                                                                                                                              | —                                                | neutral                         |
| Cursor                                                          | Provider defaults (5 min on Claude, 30 min on GPT-5.6); cache usage not visible on the live wire                                                  | 25× on Claude, 10× on GPT-5.4                    | exact, unconfirmed              |
| Amp credits; OpenHands provider                                 | The upstream's; the TTL Amp requests is unknown (assume 5 min)                                                                                    | the upstream's                                   | estimated                       |
| Bedrock, Amazon Nova                                            | 5 min, sliding; at most 20K tokens cacheable                                                                                                      | 1× / 0.1× (unverified)                           | exact                           |
| Ollama                                                          | Until the model unloads: `keep_alive`, 5 min after the last request by default                                                                    | latency only                                     | exact (latency)                 |
| llama.cpp server, vLLM, LM Studio                               | Until displaced by other prompts                                                                                                                  | latency only, 10–200× time to first token        | capacity                        |

Two consequences shape every use of this table:

- **There is no intermediate price tier.** A request either reads the prefix at the
  cache rate or rewrites it. A Claude Code subscriber who replies after 2 minutes
  pays the same as one who replies after 55; at about 60 minutes the next turn costs
  40 times as much on Opus 5.5. A two-step decay exists only where one request mixes
  lifetimes, for example a client that marks its system prompt for 1 hour and the
  rolling conversation for 5 minutes.
- **The stake is the absolute difference, not the ratio.** The saving from a warm
  reply is the prefix size times the base input price times the difference between
  the cold and warm multipliers. For a 150k-token prefix it ranges from about $1.15 on
  Opus 5.5 with a 1-hour cache, through about $0.27 on Gemini 3.1 Pro or Kimi K3, to
  under $0.05 on MiniMax or DeepSeek Flash.

## Agents

| Agent       | Cache control                                                                                                                                                                                                                                                                                        | Dynamic content in the cached prefix                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Source                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | Breakpoints on the identity line, the main system prompt and the last message block (from the second turn, also the preceding assistant reply). TTL settable: `CLAUDE_CODE_PROMPT_CACHE_TTL`, `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL` (v2.1.242+); 1 h by default on subscriptions within plan usage | Version 2.1.142: end of the main system prompt holds the environment section (working directory, Git repo flag, platform, shell, OS version, model) and **Git status** (branch, user, changes); first message: skills list, **today's date**, CLAUDE.md. Version 2.1.280: the environment section, model, skills list and **today's date** move to a `role: "system"` entry of `messages`, placed right after the first user message and kept there on later turns; the first user message carries **Git status** and CLAUDE.md. Billing header carries the version | Recorded request `crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/claude-code/2.1.142/request.json`; 2.1.280: two-turn `claude -p` capture against a local endpoint, 2026-10-11, not yet committed (EP15 in the Enabled Practices plan commits it); system-role entry: `a_prompt_between_placeholder_reads_a_system_role_message_last` in `crates/llm-api-proxy/src/scenario/mod.rs`; <https://code.claude.com/docs/en/prompt-caching> |
| Codex       | Automatic (OpenAI); `prompt_cache_key` = session/thread ID unless overridden; sets no retention                                                                                                                                                                                                      | Environment context: working directory, shell, **date**, timezone, permissions, AGENTS.md. Instruction item ID derived from the **thread ID**                                                                                                                                                                                                                                                                                                                                                                                                                       | `third-party/codex/codex-rs/core/src/client.rs:646-668`; `core/src/session/world_state.rs:266-286`                                                                                                                                                                                                                                                                                                                                                 |
| Gemini CLI  | Implicit only                                                                                                                                                                                                                                                                                        | First message: **date**, OS, temp directory, optional folder tree, memory; system instruction varies with sandbox and Git presence                                                                                                                                                                                                                                                                                                                                                                                                                                  | `third-party/gemini-cli/packages/core/src/utils/environmentContext.ts:50-110`; `prompts/promptProvider.ts:237-250`                                                                                                                                                                                                                                                                                                                                 |
| goose       | Breakpoints on system, last tool, last two user messages; `cache_ttl` configurable (`"1h"`)                                                                                                                                                                                                          | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `third-party/goose/crates/goose-provider-types/src/formats/anthropic.rs:126-134, 525-600`                                                                                                                                                                                                                                                                                                                                                          |
| opencode    | Breakpoints on system, last tool, last two messages; always 5 minutes (vendored Go version)                                                                                                                                                                                                          | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `third-party/opencode/internal/llm/provider/anthropic.go:60-193`                                                                                                                                                                                                                                                                                                                                                                                   |
| cline       | One breakpoint on the last user text part; always 5 minutes                                                                                                                                                                                                                                          | —                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `third-party/cline/sdk/packages/llms/src/providers/ai-sdk.ts:401-425`                                                                                                                                                                                                                                                                                                                                                                              |

**From Codex 0.155, only an ephemeral fork keeps the parent's cache key.** A fork
gets a new thread ID. Since Codex `bc5957eac9`
(2026-09-11, "Preserve parent cache affinity for ephemeral forks", first released
in 0.155.0-alpha.4) an **ephemeral** fork of a root session sends the parent's
session ID as its `prompt_cache_key` (`fork_cache_key` in
`core/src/session/session.rs`); a non-ephemeral fork sends its own and is expected
to start cold. `codex exec fork --ephemeral` and the app-server's `thread/fork`
with `ephemeral: true` both take the ephemeral path. The app-server's
`experimentalPredictionMode` also inherits the loaded parent's effective
configuration, tools and history "to maximize prompt-cache reuse". Codex 0.154.0,
the version the dev shell pins, predates both: every fork there sends its own
thread ID as `prompt_cache_key`, and `thread/fork` has no
`experimentalPredictionMode` field. The fork's new thread ID does **not** break
the prefix, although the table above derives the instruction item's ID from it: a
durable fork's input reproduces the parent's byte for byte (the measured matrix
below).

## Measured Fork Matrix

Measured 2026-10-11 (the codex-acp row 2026-10-12, the opencode row re-measured on
1.17.9 2026-10-18, unchanged from 1.14.31) by
`e2e_agent_fork_reproduces_parent_prefix`
(`tests/e2e-tests/acp-client-runs-scenario/tests/agent_fork.rs`), real agent
binaries against the scenario LLM mock. Each row compares the fork's first request
with the parent's last request — tools, then system instructions, then each
conversation item, canonically serialized, Anthropic `cache_control` markers
excluded — and then checks that the parent's last answer and the question follow.
The test asserts every row as recorded here — the prefix result and whether the
fork sends its own `prompt_cache_key` — and fails when an agent's version no longer
matches its row.

| Agent           | Version | Mechanism                                                | Prefix   | First divergence | `prompt_cache_key` |
| --------------- | ------- | -------------------------------------------------------- | -------- | ---------------- | ------------------ |
| Claude Code     | 2.1.272 | `--resume <id> --fork-session` (process)                 | match    | —                | none sent          |
| Claude Code     | 2.1.272 | session-file reconstruction                              | diverges | `messages[0]`    | none sent          |
| Codex           | 0.154.0 | `codex exec fork --ephemeral` (process)                  | diverges | `tools`          | fork's own         |
| Codex           | 0.154.0 | `codex exec fork` (process)                              | match    | —                | fork's own         |
| Codex           | 0.154.0 | app-server `thread/fork`, `ephemeral: true` (in process) | diverges | `tools`          | fork's own         |
| Codex           | 0.154.0 | app-server `thread/fork` (in process)                    | match    | —                | fork's own         |
| goose           | 1.50.1  | ACP `session/fork` (in process; served, not advertised)  | match    | —                | none sent          |
| claude-code-acp | 0.52.0  | ACP `session/fork` (in process; advertised)              | match    | —                | none sent          |
| codex-acp       | 0.13.0  | `codex exec fork --ephemeral` of its thread (process)    | diverges | `tools`          | fork's own         |
| opencode        | 1.17.9  | ACP `session/fork` (in process; advertised)              | match    | —                | none sent          |

What the rows show:

- **An ephemeral Codex thread has fewer tools.** The goal tools (`get_goal` and its
  siblings) are offered only to persisted threads ("ephemeral thread does not
  support goals", `app-server/src/request_processors/thread_goal_processor.rs`), so an ephemeral fork's `tools`
  array ends early and the whole prefix misses. A durable fork reproduces the
  prefix but, on every version, sends its own cache key; an ephemeral fork gets the
  parent's key only from 0.155. So **no Codex fork is cache-eligible on the pinned
  0.154.0**, and from 0.155 an ephemeral fork has the key without the prefix
  unless 0.155 also offers it the goal tools — for the matrix to re-measure when
  the pin moves. `select_fork_mechanism` keeps choosing the ephemeral fork
  (`codex exec fork --ephemeral`, or `thread/fork` with `ephemeral: true`): with
  neither form cache-eligible on 0.154.0 it is the one that persists nothing, and
  it is the only form that can become eligible.
- **A codex-acp parent is forked by the Codex CLI, and diverges at `tools`.**
  codex-acp 0.13.0 serves no `session/fork`, so its parent is forked with
  `codex exec fork --ephemeral` of the thread behind the ACP session. The fork is a
  different Codex build (the CLI, 0.154.0) from the one that served the parent
  (codex-acp's embedded Codex), so its tool list differs within the first
  tool; that fork carries the parent's conversation but is not cache-eligible.
- **Reconstruction loses Claude Code's attachments.** Claude Code records the
  environment `<system-reminder>` blocks of the first message (working directory,
  platform, model, date) as transcript attachments and replays them on resume. A
  reconstructed session file carries the user's words only, so the first message
  differs and the fork writes the whole prefix again. Reconstruction remains the
  fallback for Claude Code, Gemini CLI and Qwen Code when no native fork is
  available. It is never used for Codex: a codex-acp parent (0.13.0 answers
  `session/fork` with "Method not found") is forked with
  `codex exec fork --ephemeral` of the Codex thread behind its ACP session
  ([Persistent Agents → How a fork is made](../Persistent-Agents.md#how-a-fork-is-made)).
- **Claude Code's fork leaves nothing behind.** `--no-session-persistence` on the
  fork does not change its prefix (measured on 2.1.272), so the process fork writes
  no transcript. A parent with a turn in flight is forked at its latest completed
  turn with `--resume-session-at <entry uuid>`.
- **Pin the model.** A Claude Code resume or fork without `--model` (or
  `ANTHROPIC_MODEL`) adopts the model recorded in the transcript's replies; against
  the mock that is the mock's reply model, which changes the request. A pinned model
  is part of what a persistent agent pins anyway (item 6 below).

### Manager fork rows (2026-11-13)

The live counterpart is [Manager Agent → Results (2026-11-13)](../Manager-Agent.md#results-2026-11-13).
It measured real cache reads and writes per option for Claude Code 2.1.322 and
Codex 0.167.1, and two findings there apply beyond the Manager:

- A fleet launch that resumes a native session gets a fresh account, so it reads
  only the system prompt.
- Claude Code 2.1.322's first request of a session ends in a `system`-role
  message whose content is a list of text blocks; resumed requests carry the
  same text as a plain string. Its first resume therefore writes the first
  turn again.

Measured for the Manager's per-event sessions
([Manager Agent → How a Manager Session Is Made](../Manager-Agent.md#how-a-manager-session-is-made-candidates-under-evaluation),
milestone M12) by `e2e_manager_baseline_fork_after_proxy_feeding` and
`e2e_agy_fork_conversation_prefix`
(`tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`), real agent
binaries against the scenario mock, compared as above. The mock checks the
prefix the requests carry; it gives no cache figure.

| Agent           | Version | Mechanism                                                                                | Prefix   | First divergence                             | `prompt_cache_key` |
| --------------- | ------- | ---------------------------------------------------------------------------------------- | -------- | -------------------------------------------- | ------------------ |
| goose           | 1.50.1  | ACP `session/fork` after proxy feeding (proxy-fed baseline)                              | match    | —                                            | none sent          |
| claude-code-acp | 0.52.0  | ACP `session/fork` after proxy feeding (proxy-fed baseline)                              | match    | —                                            | none sent          |
| opencode        | 1.14.31 | ACP `session/fork` after proxy feeding (proxy-fed baseline)                              | match    | —                                            | none sent          |
| Codex           | 0.154.0 | app-server `thread/fork` after proxy feeding (proxy-fed baseline)                        | match    | —                                            | fork's own         |
| agy             | 1.5.5   | language-server `ForkConversation`, opened with ACP `session/load` (agy in-process fork) | diverges | system prompt (`Conversation ID: <fork id>`) | none sent          |

- **Fed turns survive a fork.** The proxy-fed baselines were fed five Manager
  Journal entries, each answered by the proxy with one fixed reply, then forked,
  fed three more and forked again. Every fork's first request reproduces the fed
  baseline, its fixed replies and then the question. The second fork also starts
  with the prefix the first fork inherited, eight conversation items further
  on, which is within Anthropic's 20-block lookback, so the cache entry the
  first fork's request writes is reachable. The entries were fed as prompts; the
  monitor-notification feed of
  [Active Proxy → Journal-feed turns](../Active-Proxy.md#journal-feed-turns-manager-proxy-fed-baseline)
  is not measured yet.
- **An agy fork reads no cache.** agy 1.5.5's ACP server serves no
  `session/fork`; its in-process language server forks with
  `ForkConversation`. The fork's system prompt ends with its own conversation
  ID and artifact directory, and Gemini's prefix starts with the system
  instruction, so nothing past it is shared. The tools and the parent's history
  are carried unchanged. Rewinding the parent itself
  (`RevertToCascadeStep`) keeps its ID, which is why an earlier prototype that
  rewound measured about 98% cache reads.
- **Proxy prefix normalization (2026-11-14).** The proxy's
  TEST-ONLY normalizer ran on the requests these agents really sent
  ([Manager Agent → Prefix normalization](../Manager-Agent.md#prefix-normalization-g)).
  The mock serves agy's requests translated to chat completions, so the system
  prompt is `messages[0]`.

  | Agent       | Version | Mechanism                                | Prefix without normalization        | Prefix with normalization | What normalization rewrote                             |
  | ----------- | ------- | ---------------------------------------- | ----------------------------------- | ------------------------- | ------------------------------------------------------ |
  | agy         | 1.5.5   | `ForkConversation`                       | diverges at the system prompt       | match                     | the fork's `Conversation ID` to the parent's           |
  | Claude Code | 2.1.322 | process fork (`--resume --fork-session`) | diverges at the environment message | match                     | the environment message, string to text blocks         |
  | Claude Code | 2.1.300 | process fork                             | match                               | match                     | nothing (the environment is in the first user message) |

  The tests are `e2e_agy_fork_conversation_prefix` and
  `e2e_g_restores_the_first_requests_environment_in_a_claude_fork`, run with
  the test crate's `manager-feed-poc` feature. `AH_TEST_CLAUDE` names the
  Claude Code binary, here 2.1.322, the version measured live.

- **Versions.** The dev shell pins agy 1.2.3, which has no `acp` subcommand,
  so the agy row runs an agy named by `AH_TEST_AGY`. The Claude Code and
  opencode in the dev shell (2.1.300 and 1.14.31) are newer or older than the
  rows of the table above, which therefore need re-measuring.

### The Manager's cache-parity rule (2026-11-14)

The operator requires every Manager mechanism to read the cache as well as a
session that continues forward, the baseline answering each event as its own
next turn ([Manager-Agent.md, FM-AREQ35](../Manager-Agent.md#fm-areq35-every-manager-mechanism-reads-the-cache-as-well-as-continuing-forward)).
The mechanisms send the same journal in the same order on one account, so a
mechanism that reads less is a defect: one of the details below, or one not yet
listed, differs in its requests. Each one found is added here with the
measurement that found it.

## What Breaks Prefix Identity

Between a session and a fork or rebuild launched later:

1. **Working directory** — Claude Code, Codex and Gemini CLI all include it.
2. **Git state** — Claude Code's Git status; Gemini CLI's Git-presence flag.
3. **Date** — Claude Code's first message (2.1.142) or system-role environment entry
   (2.1.280), Codex's environment context, Gemini CLI's first message.
4. **Agent version** — prompt and tool changes; Claude Code's billing header.
5. **Tool set** — MCP servers, plugins, skills, permission and sandbox modes.
6. **Model and reasoning settings** — each model has its own cache; effort and
   thinking changes invalidate message caches on most models.
7. **Platform, shell, OS version, CLAUDE.md or AGENTS.md edits.**
8. **Codex thread identity.**
9. **Account boundary** — a different Anthropic workspace or Claude subscription seat, OpenAI
   organization or ChatGPT subscription account, Google Cloud project / Gemini OAuth account, or
   xAI account.
10. **Time** — a gap longer than the lifetime, or more than about 20 new content
    blocks between two Anthropic requests.

Persistent agents, forks, crash-restored sessions, and cross-executor migrated
sessions therefore run in a fixed directory without Git state, under a pinned
agent version, model, tool configuration and **durable `associated_account`**
([Persistent Agents](../Persistent-Agents.md#bounding-a-materialized-agent-edits-and-rebuilds)
and [Credentials Management → Session-to-Account Affinity and Persistence](../Credentials-Management.md#session-to-account-affinity-and-persistence)).
Item 8 is settled for Codex 0.154.0 by the measured matrix above: the fork's new
thread ID does not change the request prefix, but no fork keeps the parent's cache
key on that version. Item 3 (whether a fork taken on a later day re-emits the
date) is not exercised by the fork tests, which run within one day.

## Per-Account Prompt-Cache Isolation and Empirical MITM Research Protocol

> **Status:** Implemented (`RAR1` in
> [`2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org`](../../milestones/2026-10-15-Repository-Account-Routing-and-Session-Affinity.milestones.org)):
> documentation audit 2026-10-16, probe and telemetry landed, simulator findings
> recorded below; real-account measurements pending accounts (see
> [Empirical Findings](#empirical-findings-2026-10-16)).
> Serves: [`RAR-AREQ6`, `RAR-AREQ7`](../Credentials-Management.md#authoritative-requirements).

When an operator has multiple accounts for the same provider (for example, two
Claude Pro/Max subscription accounts, two ChatGPT Plus/Pro accounts on
`chatgpt.com/backend-api/codex/responses`, two Gemini CLI OAuth accounts, or
personal vs. company API keys), Agent Harbor's session lifecycle (forking, crash
restore, `switch-os` executor migration) and automated credential switcher must
know whether switching from account $A$ to account $B$ mid-session invalidates
the prompt cache and incurs a full cold-cache write penalty.

### Upstream Documentation Baseline vs. Subscription Reality

Audited 2026-10-16 against each provider's own documentation (every page below
was fetched and read on that date). Quotes are verbatim; "not documented" means
the page set was read and says nothing on the point.

| Provider / Surface                                                                                | Documented cache isolation boundary                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | TTL / lifetime                                                                                                                                                                                                                              | Minimum prefix                                                                                                                                                                                                     | Cache usage fields                                                                                                                                                                                 | Price vs. base input                                                                                                                       | Left open by the docs (probe question)                                                                                                                                                                     |
| ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Anthropic Messages API (`api.anthropic.com`)                                                      | "Caches are isolated per workspace, ensuring data separation between workspaces within the same organization" (Claude API, Claude Platform on AWS, Microsoft Foundry); "Bedrock and Google Cloud maintain organization-level cache isolation"; "Different organizations never share caches, even if they use identical prompts." [1] The workspace a key resolved to is returned in the `anthropic-workspace-id` response header [2]. The date isolation moved from organization to workspace is not on the page or in the release notes. | 5 min default, "refreshed for no additional cost each time the cached content is used"; `"ttl": "1h"` optional (no beta header needed [2]); measured "from the start of the request that writes or reads the cache entry" [1]               | 512 (Fable/Mythos 5.x, Opus 5/5.5, Sonnet 5.5, Haiku 5.5); 1,024 (Opus 4.8, Sonnet 5, Sonnet 4.x, Opus 4/4.1); 2,048 (Opus 4.7, Haiku 3.5); 4,096 (Opus 4.5/4.6, Haiku 4.5); shorter prompts silently uncached [1] | `cache_creation_input_tokens`, `cache_read_input_tokens`, `cache_creation.ephemeral_5m_input_tokens` / `ephemeral_1h_input_tokens` (their sum equals `cache_creation_input_tokens`) [1]            | write 1.25× (5 min) / 2× (1 h); read 0.1× (0.05× Opus 5.5 / Sonnet 5.5; 0.025× Fable 5.1 / Mythos 5.1) [1]                                 | Two keys in one workspace share; two workspaces do not — documented. Probe: confirm both on the wire.                                                                                                      |
| Claude Code subscription (`claudeAiOauth`)                                                        | "Caches are isolated between organizations, and on some providers, between workspaces within an organization. Within those boundaries, any two requests with the same model and prefix read the same cache"; for API key or subscription "the cache lives in Anthropic's infrastructure" [3]                                                                                                                                                                                                                                              | Claude Code "requests the one-hour TTL only on a Claude subscription within your plan's included usage"; 5 min once usage credits apply, for API keys, and for subagents [3]                                                                | as API                                                                                                                                                                                                             | as API                                                                                                                                                                                             | as API (subscription traffic is plan quota, priced here as API-equivalent)                                                                 | Which organization/workspace an individual Pro/Max seat maps to is **not documented**: whether two personal subscriptions, or two seats of one Team/Enterprise org, share a cache is the probe's question. |
| OpenAI API (`api.openai.com/v1/responses`, `/v1/chat/completions`)                                | "Caches are not shared across organizations and cannot be reused across regional processing boundaries"; within an organization routing depends on load, a prefix hash and `prompt_cache_key` [4]. Sharing across **projects or API keys of one organization is not documented**.                                                                                                                                                                                                                                                         | GPT-5.6+: `prompt_cache_options.ttl`, only value `30m` (default), refreshed on reuse; earlier models: `prompt_cache_retention` `in_memory` ("around 5 to 10 minutes of inactivity, up to one hour") or `24h` (default for non-ZDR orgs) [4] | 1,024 tokens (GPT-5.6+); earlier models round `cached_tokens` down to multiples of 128 [4]                                                                                                                         | Responses `usage.input_tokens_details.cached_tokens` and `cache_write_tokens` [4]; Chat Completions `usage.prompt_tokens_details.cached_tokens` [5] and `cache_write_tokens` (openai-python types) | write 1.25× on GPT-5.6+, no write charge before; reads "discounted up to 95%" (model table) [4]                                            | Probe: same-org keys/projects share? (expected yes, undocumented); cross-org isolated (documented).                                                                                                        |
| Codex ChatGPT plan (`chatgpt.com/backend-api/codex/responses`)                                    | **Not documented** (isolation and TTL); Codex credit billing lists "Cached input tokens" rates and "has no separate cache-write charge" [6]                                                                                                                                                                                                                                                                                                                                                                                               | not documented                                                                                                                                                                                                                              | not documented                                                                                                                                                                                                     | `cached_tokens` (Responses shape)                                                                                                                                                                  | credits table [6]                                                                                                                          | Probe: replay one prefix + `prompt_cache_key` across two ChatGPT accounts (`chatgpt-account-id` + bearer) — `cached_tokens == 0` on $B$?                                                                   |
| Google Gemini API (`generativelanguage.googleapis.com`) / Vertex AI / Gemini CLI (`cloudcode-pa`) | Gemini API: **not documented**. Vertex: "Google Cloud uses your project number to isolate cached data, and cached content is never shared across projects" [7]                                                                                                                                                                                                                                                                                                                                                                            | explicit caches: "If not set, the TTL defaults to 1 hour", no bounds [8]; Vertex implicit prefixes "Up to 24 hours" [7]                                                                                                                     | 4,096 (Gemini 4 Argon, 3.8/3.6 Flash, 3.1 Pro Preview), 2,048 (2.5 Flash/Pro) [8]; Vertex lists 6,144 for some 3.x models [7]                                                                                      | `usageMetadata.cachedContentTokenCount` [9] (Interactions API: `usage.total_cached_tokens` [10])                                                                                                   | cached input 10% of input; explicit storage 1.00–4.50 USD per 1M tokens per hour [11]; Vertex implicit "90% discount", no storage cost [7] | Probe: two API keys / two `oauth-personal` accounts on one project vs two projects.                                                                                                                        |
| xAI Grok (`api.x.ai`, `cli-chat-proxy.grok.com`)                                                  | **Not documented** by team or key; "Since cache entries are stored per-server", `x-grok-conv-id` (Responses: `prompt_cache_key`) routes a conversation to one server [12]                                                                                                                                                                                                                                                                                                                                                                 | not specified: "Cache entries can be evicted at any time due to server load or restarts" [12]                                                                                                                                               | not documented                                                                                                                                                                                                     | `usage.prompt_tokens_details.cached_tokens` (Chat), `usage.input_tokens_details.cached_tokens` (Responses), `usage.cached_prompt_text_tokens` (gRPC); no write field [12]                          | per-model cached price, e.g. grok-4.7 2.00 → 0.50 USD per 1M (0.25×); no write surcharge documented [13]                                   | Probe: isolated per team / OAuth bearer?                                                                                                                                                                   |

Sources (all accessed 2026-10-16):
[1] <https://platform.claude.com/docs/en/build-with-claude/prompt-caching>;
[2] <https://platform.claude.com/docs/en/release-notes/overview>;
[3] <https://code.claude.com/docs/en/prompt-caching>;
[4] <https://developers.openai.com/api/docs/guides/prompt-caching>;
[5] <https://developers.openai.com/cookbook/examples/prompt_caching101>;
[6] <https://developers.openai.com/codex/pricing.md>;
[7] <https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/context-cache/context-cache-overview>
(redirect target of <https://cloud.google.com/vertex-ai/generative-ai/docs/context-cache/context-cache-overview>);
[8] <https://ai.google.dev/gemini-api/docs/generate-content/caching>;
[9] <https://ai.google.dev/api/generate-content>;
[10] <https://ai.google.dev/gemini-api/docs/caching>;
[11] <https://ai.google.dev/gemini-api/docs/pricing>;
[12] <https://docs.x.ai/developers/advanced-api-usage/prompt-caching/> (and its
`how-it-works`, `usage-and-pricing` child pages);
[13] <https://docs.x.ai/developers/pricing>.

What the audit settles for `upstream_account_fingerprint`
([Credentials Management → Session-to-Account Affinity](../Credentials-Management.md#session-to-account-affinity-and-persistence)):
Anthropic API keys group by **workspace** (`anthropic-workspace-id`), OpenAI API
keys by **organization** (`OpenAI-Organization`), Vertex by **project**. For every
subscription/OAuth surface (Claude Pro/Max, ChatGPT plans, Gemini CLI personal,
xAI) the docs name no boundary, so the fingerprint defaults to the **account**
(e.g. `chatgpt-account-id`) until a real two-account probe shows sharing.

### Empirical MITM Probe Protocol (`probe_account_cache_affinity.py`)

`just probe-account-cache-affinity` (`scripts/probe_account_cache_affinity.py`)
measures per-account cache boundaries without modifying agent binaries. Each
scenario is one `llm-api-proxy raw-tls-mitm-launch` session whose child is the
probe's own driver (or, for the native scenario, a real agent command), with:

- `--account-credential ID=PROFILE.json` (repeatable) and `--active-account-file`:
  the MITM replaces every **account-bound** request header — `Authorization`,
  `x-api-key`, `chatgpt-account-id`, `OpenAI-Organization`
  (`ACCOUNT_BOUND_HEADERS` in `crates/llm-api-proxy/src/account_cache.rs`) — with
  the active profile's, re-reading the file on every request so the driver
  switches $A \to B$ between turns while the prefix stays byte-identical. A
  profile with `rewrite_only` narrows the rewrite on purpose (the
  Authorization-only negative control). Profiles are refused under a
  third-party grant (`account_credential_rewrite_forbidden`).
- `--cache-affinity-ledger`: one JSONL record per inference request/response pair
  in `<out-dir>/cache-affinity-ledger.jsonl` — credential id and source, the
  credential's `upstream_account_fingerprint`, rewritten header names (never
  values), status, provider error type, `Retry-After`, the request's prefix
  fingerprint, `cache_read_tokens` / `cache_creation_tokens` through the shared
  `ah_llm_cost` normalizer, and the turn's `AccountCacheAttribution`
  (`account_switched`, `previous_account_id`,
  `cross_account_cache_cold_reset`, expected/abandoned warm-prefix tokens) from
  `ah_llm_cost::AccountCacheTracker`, which keys warm-prefix state by
  `(session_id, upstream_account_fingerprint)`. On exit the launcher writes
  `<out-dir>/cache-affinity-summary.json`: every turn attributed to the credential
  active for it, plus per-credential totals.

Scenarios (each with its own deterministic prefix of 4,096 words — at least 4,096
tokens, so every provider's documented minimum is met):

1. **`control` ($A \to A$)**: warm-up, then a replay on $A$. A replay without a
   cache read marks the run inconclusive (prefix divergence or below minimum).
2. **`cross-account` ($A \to B$)**: warm-up on $A$, then the replay with every
   account-bound header rewritten to $B$. `cache_read == 0` with a write means the
   provider isolates $A$ and $B$; a read of the prefix means they share a cache
   namespace (so `upstream_account_fingerprint` must group them).
3. **`cross-account-authorization-only`**: the same switch rewriting only
   `Authorization` (generated when $B$'s profile carries more than one header):
   does the provider refuse a bearer paired with another account's
   `chatgpt-account-id` / organization?
4. **`same-org` ($A \to A_2$)**: two keys/seats of one organization or workspace.
5. **`wait-out` ($A \xrightarrow{\Delta t} A$)** for each `--wait-seconds`
   (default 120 s and 360 s, either side of a 5-minute TTL).
6. **`after-429`**: warm-up, a throttled request, $\Delta t$, replay — does a 429
   evict the warm prefix?
7. **`f8`** (F8 in [Fault Injection](Fault-Injection-and-Credential-Switching.md#experiment-matrix)):
   the response is held in flight for $\Delta t \in \{60, 180, 600, 900\}$ s
   against a client timeout (`--client-timeout-seconds`, default 300 s): does the
   client survive, and is $A$'s prefix still warm for the next turn?
8. **`native`**: `--native-command-a` / `--native-command-b` run a real agent under
   its own $A$ login and then resume it under $B$, attributed by the redacted
   credential each presented (no rewrite).

`--mode simulator` (the default, and the CI step in `.github/workflows/ci.yml`)
runs every scenario against `llm-api-proxy account-cache-simulator`
(`crates/llm-api-proxy/src/account_cache_simulator.rs`): per-credential cache
partitions modelled on the documented boundaries above, `403 AccountMismatch`
for account headers that do not belong to the bearer, TTL expiry on a virtual
clock, scripted 429s and holds (scaled by `--time-scale`). Its outcomes are known
in advance, so a mismatch fails the run: simulator rows validate the probe and
the telemetry, they are not provider measurements. `--mode real --provider
anthropic|openai --model M --account ID=PROFILE.json --account-a ID
[--account-b ID] [--same-org-account ID] --confirm-real-spend` runs the same
scenarios (except the scripted `after-429` and `f8`, which a real provider cannot
be made to produce) against the provider.

The ledger rows (date, redacted fingerprints, relationship, provider, model, prefix
SHA-256, cache reads/writes, TTL outcome) are recorded below and calibrate the
default `wait-out-session-limit-up-to` (`RAR5`) and `SelectionStrategy::Auto`
weights.

### Empirical Findings (2026-10-16)

**Real provider accounts: two-account rows not measured.** On the `m3` workstation
on 2026-10-16 there were no provider API keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`,
`GEMINI_API_KEY` / `GOOGLE_API_KEY`, `XAI_API_KEY` all unset), the Agent Harbor
credential registry had no `accounts.toml`, and the only provider logins were one
Claude Code subscription (`claudeAiOauth`) and one Codex ChatGPT sign-in. With one
account per provider none of the account-boundary questions (scenarios 2–4:
`cross-account`, `cross-account-authorization-only`, `same-org`, `native`) can be
asked, for any provider, and subscription OAuth tokens were deliberately not
replayed by the probe's own client outside the agent that owns them. Those rows
stay **not measured (2026-10-16, `m3`, one account per provider)**; the provider
table's "left open" column is the remaining backlog, and the probe's real mode runs
it unchanged once two credential profiles per provider exist. (Two files in the
macOS Agent Harbor credential store, `keys/api-key/grok.json` and
`keys/work/codex.json`, are test fixtures, not accounts.) What one account _can_
answer — each real agent's client timeout under a held request and same-account
warm-prefix survival across that hold — was measured by `RAR5` (below).

**Simulator (CI mode), run `20261015T231317Z`** (`just
probe-account-cache-affinity`, 2026-10-16 local time), `llm-api-proxy` from this
change, model `sim-model`, TTL 300 virtual seconds, 4,096-token prefix, F8 holds
at `--time-scale 0.005` against a 300 s client timeout. Every row matched the
simulator's model (credential ids carry a `sim-` prefix in the ledger):

| Scenario                         | Credentials (ledger order)             | HTTP                           | `cache_read`  | `cache_write` | `cross_account_cache_cold_reset` |
| -------------------------------- | -------------------------------------- | ------------------------------ | ------------- | ------------- | -------------------------------- |
| control                          | codex-a → codex-a                      | 200, 200                       | 0, 4096       | 4096, 0       | no, no                           |
| cross-account                    | codex-a → codex-b                      | 200, 200                       | 0, 0          | 4096, 4096    | no, **yes**                      |
| cross-account-authorization-only | codex-a → codex-b (Authorization only) | 200, **403** `AccountMismatch` | 0, 0          | 4096, 0       | no, no                           |
| same-org                         | org1-key1 → org1-key2                  | 200, 200                       | 0, 4096       | 4096, 0       | no, no                           |
| wait-out 120 s                   | codex-a → codex-a                      | 200, 200                       | 0, 4096       | 4096, 0       | no, no                           |
| wait-out 360 s                   | codex-a → codex-a                      | 200, 200                       | 0, 0          | 4096, 4096    | no, no                           |
| after-429, 120 s                 | codex-a ×3                             | 200, 429, 200                  | 0, 0, 4096    | 4096, 0, 0    | no                               |
| after-429, 360 s                 | codex-a ×3                             | 200, 429, 200                  | 0, 0, 0       | 4096, 0, 4096 | no                               |
| F8 hold 60 s / 180 s             | codex-a ×3                             | 200, 200, 200                  | 0, 4096, 4096 | 4096, 0, 0    | no                               |
| F8 hold 600 s / 900 s            | codex-a → codex-a                      | 200, client timeout, 200       | 0, 0          | 4096, 4096    | no                               |

What these rows establish, and what they do not:

- The pipeline separates the two outcomes that matter: a cross-partition switch
  is recorded as a cold reset priced at a full prefix write, a same-partition key
  switch as a switch without one, and an Authorization-only rewrite of a
  subscription credential is refused rather than silently attributed to $A$. The
  same sequence (nine exchanges on one session) is the regression test
  `test_mitm_two_account_cache_isolation_probe_end_to_end` in
  `crates/llm-api-proxy/src/mitm.rs`.
- A rewrite must replace **all** account-bound headers. That is a property of
  Codex's wire format (bearer plus `chatgpt-account-id`) whichever way a real
  provider partitions its cache, so `RAR5`'s runtime switcher rewrites the full
  set (`AccountCredentialRewriter`'s default).
- The TTL, 429 and F8 rows exercise the simulator's 5-minute model. The real
  agents' $T_{\text{client\_max}}$ and same-account survival across a held wait
  were measured by `RAR5` (next section); whether a real provider's 429 preserves
  the entry, and the real two-account rows, remain not measured on `m3`.

#### Real-agent F8 calibration (`RAR5`, 2026-10-16, host `m3`)

`just probe-account-cache-affinity agent-hold --agent <claude|codex> --confirm-real-spend
--f8-seconds <dt>` runs the **real agent binary** under `llm-api-proxy
raw-tls-mitm-launch` (Claude Code through `ANTHROPIC_BASE_URL` = the MITM, as
`ah agent start`'s transparent capture launches it; Codex through `HTTPS_PROXY`). The
MITM routes the inference host to a loopback **hold-forward backend** that holds the
agent's first inference request of a run for $\Delta t$ _before_ forwarding it, then
forwards it with the agent's own headers to the real provider and streams the answer
back (so a hold costs no tokens until it is released). Every inference request is
recorded with its arrival time relative to the held one and the provider-reported
cache usage of its answer; a request that arrives while the held one is pending is
the client's retry. Each $\Delta t$ ran a fresh working directory: a warm-up turn
(no hold), then the held turn with the same prompt (Codex: `codex exec resume` of the
warm-up session, so the held turn continues its conversation). Prompts were one line
("Reply with exactly: OK"); Claude Code ran `claude-haiku-4-5`, Codex its configured
model with `model_reasoning_effort=low`. Raw reports: runs `20261016T-m3-f8` (all
four $\Delta t$, both agents), `20261016T-m3-f8b` and `20261016T-m3-f8c` (Claude
600 s / 900 s repeats).

| Agent (version, auth)                              | Hold $\Delta t$ | Client behaviour                                                               | Held / retried turn cache use                                                                                         |
| -------------------------------------------------- | --------------- | ------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| Claude Code `2.1.300`, subscription OAuth          | 60 s            | waited; answered at 62.0 s, turn completed                                     | warm-up wrote 38,910; held read 28,168, wrote 10,745                                                                  |
|                                                    | 180 s           | waited; answered at 182.1 s, turn completed                                    | warm-up wrote 38,910; held read 28,168, wrote 10,745                                                                  |
|                                                    | 600 s (×3)      | **abandoned the held request and re-sent it** at 360.3 s, 359.1 s, 359.3 s     | retries read 0 / 38,913 / 38,916 (first: write 36,625); held request released at 600 s (run f8c) read 38,916, wrote 0 |
|                                                    | 900 s (×3)      | **abandoned and re-sent** at 359.6 s, 358.5 s, 359.7 s; completed on the retry | retries read 28,168 / 38,913 / 38,916; held request released at 900 s (run f8c) read 38,916, wrote 0                  |
| Codex CLI `0.162.1`, ChatGPT sign-in (HTTPS / SSE) | 60 s            | waited; turn completed, no retry                                               | warm-up read 11,264 of 14,272; held read 14,080 of 14,310                                                             |
|                                                    | 180 s           | waited; turn completed, no retry                                               | warm-up read 11,264 of 14,272; held read 11,264 of 14,772                                                             |
|                                                    | 600 s           | waited; turn completed, no retry                                               | warm-up read 13,696 of 14,272; held read 14,080 of 14,310                                                             |
|                                                    | 900 s           | waited; turn completed, no retry                                               | warm-up read 11,264 of 14,272; held read 11,264 of 14,772                                                             |

What the calibration establishes:

- **$T_{\text{client\_max}}$(Claude Code `2.1.300`) ≈ 360 s.** In all six holds of
  600 s and 900 s the agent gave up on the held request after 358.5–360.3 s and
  retried; at 60 s and 180 s it waited. The proxy's in-flight hold limit for Claude
  is therefore the shortest observed abandonment minus a 30 s margin, **328 s**
  (`llm_api_proxy::rate_limit_wait::CLIENT_TIMEOUT_CALIBRATION`); a longer wait-out
  parks the session `Dormant`.
- **$T_{\text{client\_max}}$(Codex `0.162.1`, HTTPS transport) ≥ 900 s.** Codex waited
  through every hold, including 900 s, and completed on the held request's answer;
  the hold limit is the proven **900 s**. Codex prefers a WebSocket transport to
  `chatgpt.com/backend-api/codex/responses`; the probe's backend has no WebSocket
  relay and refused the upgrade, so Codex fell back to HTTPS — the WebSocket
  transport's timeout was **not measured**.
- **Same-account warm prefix across a held wait.** Claude Code's stable prefix
  (28,168 tokens: system prompt and tools) was read after 60 s and 180 s holds; the
  remaining 10,7xx tokens were re-written in run f8 although the prompt was
  identical, and read whole (38,916) by every later request of run f8c. A request
  released after a 600 s or 900 s hold read the whole prefix — but the client's
  own retry at ~359 s had already re-read it, so these rows show survival of an
  entry last refreshed ~240 s / ~540 s earlier (Claude Code requests the 1-hour TTL
  on a subscription: `ephemeral_1h_input_tokens`), not an untouched 600/900 s
  survival. Codex always read its stable 11,264-token prefix and read the
  conversation-specific remainder at 60 s and 600 s but not at 180 s or 900 s:
  OpenAI's cache is best-effort routing, and within 900 s there was no monotone
  expiry to measure.
- **Not measured on 2026-10-16 (`m3`):** a **real provider 429** and whether it
  preserves the account's warm entry — inducing one means exhausting the only
  subscription of each provider on the host, which the calibration does not do to a
  user's working account; every **two-account row** (above); Gemini CLI, Grok,
  OpenCode and Cursor Agent, which are installed on `m3` but had no provider login
  (`cursor-agent status`: "Not logged in"; no `~/.gemini/oauth_creds.json`,
  `~/.grok/auth.json` or OpenCode `auth.json`), so their proxy hold limit stays zero
  (always park) until measured.

## Keeping This Current

The per-agent fork tests assert prefix reproduction against each supported agent
version; when one fails, this document is updated with the new prefix-breaker
before the test is adjusted.

The [lifetime table](#cache-lifetime-by-surface) is mirrored by the surface catalog
of [Inbox Prioritization](../Inbox-Prioritization.md#surface-identification); a
change to one is made to both. A `learned` or `estimated` row moves to `exact` only
on a controlled experiment, recorded in the
[lifetime dossiers](../../docs/research/Prompt-Cache-Lifetimes/README.md).
