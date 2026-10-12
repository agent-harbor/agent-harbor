# Prompt Caching Across Providers and Agents

<!-- cspell:words llms -->

> **Status:** Survey, fetched 2026-10-09. Provider terms and agent prompt layouts
> change between releases; every claim names its source so it can be rechecked.
> Claims marked _(unverified)_ could not be confirmed against a current primary
> source.

## Why this matters

[Persistent agents](../Persistent-Agents.md) are affordable only if their forks
and repeated questions read a cached prompt prefix instead of rewriting it. Whether
that happens depends on two things outside Agent Harbor's control: how each
provider caches, and what each agent puts at the front of its requests. This
document records both, and lists what breaks prefix identity, so that
[cost and cache accounting](../LLM-Request-Capture.md#planned-changes-cost-and-cache-accounting)
can explain a miss and the per-agent fork tests can be kept honest.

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
- Minimum cacheable prefix depends on the model: 512 tokens on the newest models,
  up to 4096 on older ones. A shorter prefix silently does not cache.
- Lifetime: **5 minutes** by default, refreshed at no cost on each hit; `"ttl": "1h"`
  optional. Longer-TTL breakpoints must precede shorter ones.
- Price relative to base input: 5-minute write **1.25×**, 1-hour write **2×**, read
  **0.1×** (lower on some newest models).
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
- Current models: lifetime set by `prompt_cache_options.ttl` (`"30m"`, measured from
  the last write or reuse); writes **1.25×**, reads **0.1×**.
- Earlier models: `prompt_cache_retention` `"in_memory"` (minutes of inactivity,
  up to about an hour) or `"24h"`; writes free. `prompt_cache_key` is a routing hint.
- Usage: Responses `usage.input_tokens_details.cached_tokens` and `cache_write_tokens`;
  Chat Completions `usage.prompt_tokens_details.cached_tokens` _(unverified)_.
- Never shared across organizations. ChatGPT-plan traffic through Codex returns
  `cached_tokens`; plan-side retention is undocumented.

### Google Gemini

Sources: <https://ai.google.dev/gemini-api/docs/caching>,
<https://ai.google.dev/gemini-api/docs/pricing>.

- Implicit caching is on by default for 2.5 and later models; minimum 2,048–4,096
  tokens by model. Usage: `cachedContentTokenCount`.
- Explicit `CachedContent` carries an hourly storage price per million tokens;
  cached input is about 10% of base input. Default TTL of one hour _(unverified)_.

## Agents

| Agent       | Cache control                                                                                                                                                                                                                                                                                        | Dynamic content in the cached prefix                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Source                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | Breakpoints on the identity line, the main system prompt and the last message block (from the second turn, also the preceding assistant reply). TTL settable: `CLAUDE_CODE_PROMPT_CACHE_TTL`, `CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL` (v2.1.242+); 1 h by default on subscriptions within plan usage | Version 2.1.142: end of the main system prompt holds the environment section (working directory, Git repo flag, platform, shell, OS version, model) and **Git status** (branch, user, changes); first message: skills list, **today's date**, CLAUDE.md. Version 2.1.280: the environment section, model, skills list and **today's date** move to a `role: "system"` entry of `messages`, placed right after the first user message and kept there on later turns; the first user message carries **Git status** and CLAUDE.md. Billing header carries the version | Recorded request `crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/claude-code/2.1.142/request.json`; 2.1.280: two-turn `claude -p` capture against a local endpoint, 2026-10-11, not yet committed (EP15 in the Enabled Practices plan commits it); system-role entry: `a_prompt_between_placeholder_reads_a_system_role_message_last` in `crates/llm-api-proxy/src/scenario/mod.rs`; <https://code.claude.com/docs/en/prompt-caching> |
| Codex       | Automatic (OpenAI); `prompt_cache_key` = session/thread ID unless overridden; sets no retention                                                                                                                                                                                                      | Environment context: working directory, shell, **date**, timezone, permissions, AGENTS.md. Instruction item ID derived from the **thread ID**                                                                                                                                                                                                                                                                                                                                                                                                                       | `third-party/codex/codex-rs/core/src/client.rs:638-651, 966-997`; `core/src/session/world_state.rs:266-286`                                                                                                                                                                                                                                                                                                                                        |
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

Measured 2026-10-11 (the codex-acp and opencode rows 2026-10-12) by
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
| opencode        | 1.14.31 | ACP `session/fork` (in process; advertised)              | match    | —                | none sent          |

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
9. **Account boundary** — a different Anthropic workspace or OpenAI organization.
10. **Time** — a gap longer than the lifetime, or more than about 20 new content
    blocks between two Anthropic requests.

Persistent agents and forks therefore run in a fixed directory without Git state,
under a pinned agent version, model, tool configuration and credential account
([Persistent Agents](../Persistent-Agents.md#bounding-a-materialized-agent-edits-and-rebuilds)).
Item 8 is settled for Codex 0.154.0 by the measured matrix above: the fork's new
thread ID does not change the request prefix, but no fork keeps the parent's cache
key on that version. Item 3 (whether a fork taken on a later day re-emits the
date) is not exercised by the fork tests, which run within one day.

## Keeping This Current

The per-agent fork tests assert prefix reproduction against each supported agent
version; when one fails, this document is updated with the new prefix-breaker
before the test is adjusted.
