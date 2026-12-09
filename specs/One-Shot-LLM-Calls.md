---
title: One-Shot LLM Calls
status: Approved
last_updated: 2026-12-08
---

# One-Shot LLM Calls

> **Status:** Approved 2026-12-08, [the direct path](#a-direct-path-for-a-configured-provider)
> included. Nothing is built. The operator, 2026-12-07 (relayed by
> voice-mgr): strategy 4 of [Voice Transcription](Voice-Transcription.md#correction-strategies)
> runs "in the same way agent harbor runs any LLM - though an automatically chosen
> account/subscription", and "My idea was to launch the third-party harness in non-interactive
> mode. We cannot reliably impersonate the third-party harnesses as sometimes they build traps
> designed to catch 3rd party tools impersonating them". VUC-T7b builds the design
> test-first. The conversation-kind router
> ([External-Conversation-Routing.md → CKR-AREQ1](External-Conversation-Routing.md#ckr-areq1-one-routing-call-sends-a-new-conversation-to-the-manager-or-to-web-chat))
> is its second caller. Its plan (FM26) amends CKR-AREQ1 to cite this spec. The router's keys and
> what it does on a failure are in CKR-AREQ1, not here.
>
> _Approved 2026-12-08 by ZK (one-shot calls through the harness, warm sessions, client-side router)._
> _Approved 2026-12-08 by ZK (One-Shot-LLM-Calls, final)._

## Summary

Agent Harbor sometimes asks a model one short question for itself, with no agent session around it.
Two examples: whether a transcript's identifiers were misheard (strategy 4), and whether a new
message is for the Manager or for web chat (the router). A **one-shot call** is that question, asked
by default by **launching the user's own agent CLI in its non-interactive mode**. Only when the
caller's configuration explicitly names an endpoint of the user's own is it sent there directly
instead ([the direct path](#a-direct-path-for-a-configured-provider)). It goes through the same
launch path as `ah <agent>`, with the agent's `fast` model and the prompt. The answer comes back
under a deadline, for one user, on an account chosen as for any launch. The call is counted and
listed like any other request.

Agent Harbor never sends the request to the provider itself, and it never presents a harness's
credential as if it were that harness. The harness makes the request, as it would for the user.

One library makes these calls for every caller. Launch, account, model, deadline and failure
handling are therefore the same everywhere.

## Goals

- One path for every LLM call Agent Harbor makes for its own purposes, and that path is a launch of
  the user's agent.
- The same account choice, request capture and usage record as any other one-shot launch.
- A small, typed result that a caller can act on without parsing error strings.

## Non-goals

- Calling a provider's API directly, or reusing a harness's credential outside the harness.
- Streaming to the caller, multi-turn conversations, tool use, image or audio input.
- Redaction. The caller redacts its input before the call (below).

## The call

### Inputs

| Input       | Meaning                                                                                                                                                     |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `principal` | The user and tenant the call is made for. Required, with no default ([Where it runs](#where-it-runs)).                                                      |
| `purpose`   | A stable label naming the caller, such as `voice.contextual_pass` or `router.conversation_kind`. It is recorded with the call.                              |
| `agent`     | The agent to launch. Default: the principal's default agent.                                                                                                |
| `model`     | A model tier (`fast`, `balanced`, `strongest`) or the agent's own model name. Default `fast`.                                                               |
| `provider`  | Optional: an `[[llm-provider]]` entry of the user's own, for [the direct path](#a-direct-path-for-a-configured-provider).                                   |
| `system`    | The instructions. Text.                                                                                                                                     |
| `input`     | The question. Text, already redacted by the caller.                                                                                                         |
| `answer`    | `text`, or `json` with a schema: a JSON Schema object of at most 4 KiB, using only `object`, `string` (optionally `enum`), `number`, `boolean` and `array`. |
| `deadline`  | How long the caller waits, from the call's start. Required.                                                                                                 |
| `context`   | Optional: the session, conversation or utterance the call serves, for the call's record.                                                                    |

A caller sets `agent` and `model` only from its own configuration: `[voice.correction]
contextual_pass_model`, `contextual_pass_agent` and `contextual_pass_provider`, or `[router]
agent`, `model` and `llm-provider`. It never sets them from the content of a message.

### The launch

A one-shot call is a one-shot launch
([direct-launchers.md → One-shot launches fail fast](CLI/direct-launchers.md#one-shot-launches-fail-fast),
[One-shot launches end after the answer](CLI/direct-launchers.md#one-shot-launches-end-after-the-answer)).
It is made the way `ah <agent> --non-interactive` makes one, with the following settings:

- **The account** comes from the launch's own selection: the stored accounts by the
  [Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy), as in
  [direct-launchers.md → Host-home launches](CLI/direct-launchers.md#host-home-launches). Request
  capture applies as it does to every direct launch
  ([LLM-Request-Capture.md → When capture runs](LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs)).
- **The model** is the tier's model for the agent, from
  `agent-config.model-tiers.<tier>.<agent>`
  ([Session-Settings.md → Model and reasoning effort](Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort)).
  The names live in that table, per agent and version, not in this spec. Where the table has no
  entry for the agent, the call fails with `no_fast_model` (`no_tier_model` for another tier). It
  never runs on another model in its place
  ([Model-Selection.md](Model-Selection.md)).
- **No tools, nothing of the user's.** The agent runs with its tools off, or in its read-only or plan
  mode where it cannot turn them off. Its working directory is a fresh, empty scratch directory,
  never the user's repository, and the directory is deleted after the call. It holds nothing but
  the answer schema's file for an agent that takes its schema as a file, because a sandboxed agent
  sees only that directory. It keeps no session
  history where the agent offers that, for example Claude Code's `--no-session-persistence` and
  Codex's `--ephemeral`.
  It loads none of the user's own customizations either: instruction files such as
  `~/.claude/CLAUDE.md`, skills, plugins, hooks and MCP servers. For Claude Code this is
  `--safe-mode`, which keeps the account's login (`--bare` accepts only an API key). Measured
  2026-12-09: without it, the request carried the user's `CLAUDE.md`.
- **Standard input is closed** (`/dev/null`): the prompt goes in the agent's own argument. An agent
  given an open, empty pipe may wait for input; Claude Code 2.1.322 waits 3 s and then reports
  "stdin data received in 3s, proceeding without it" (measured on xps-nixos, 2026-12-08). A warm
  session is the exception: its questions arrive on standard input by design.
- **The answer form:** the agent's JSON output mode, with its schema option where it has one. The
  answer is validated against the schema in every case.
- **The deadline:** at the deadline the agent's process group is killed, and the call fails with
  `timeout`.

`ah ask`'s agent dispatch is not this path. Today it skips account selection and transparent
capture, and it does not apply its timeout (`crates/ah-cli/src/parallel_query.rs`).

### The per-agent table

How each agent is launched for a one-shot call lives in a shipped table,
`ah-lib://agent-config/one-shot.toml` (name proposed). Like `model-tiers.toml`, every row is grounded
in the agent's documentation or installed source and keyed by the agent's version, and the table is
kept current the same way as the model tiers
([the issue](../issues/2026-12-07-the-shipped-model-tiers-leave-out-codex-whose-own-model-catalog-names-gpt-6-luna-its-fast-model.org)).
Each row gives:

- the non-interactive mode;
- the model option;
- the JSON output and schema options;
- how tools are turned off, or the read-only mode;
- the working-directory option;
- any setting a headless run needs.

The first rows, grounded in the installed `--help` of each agent on 2026-12-07:

| Agent                    | Mode                | Model     | Answer                                  | Tools off / read-only    | Working directory                                               |
| ------------------------ | ------------------- | --------- | --------------------------------------- | ------------------------ | --------------------------------------------------------------- |
| Claude Code 2.1.322      | `-p`                | `--model` | `--output-format json`, `--json-schema` | `--tools ""`             | the process's working directory                                 |
| Codex CLI 0.169.0        | `exec`              | `-m`      | `--json`, `--output-schema`             | `--sandbox read-only`    | `-C`                                                            |
| Gemini CLI 0.68.0        | `-p`                | `-m`      | `--output-format json`                  | `--approval-mode plan`   | the process's; needs `GEMINI_CLI_TRUST_WORKSPACE=true` headless |
| Antigravity (agy) 1.5.23 | `-p`                | `--model` | `--output-format json`, `--json-schema` | `--mode plan`            | `--add-dir` with `--new-project`                                |
| OpenCode 1.19.5          | `run`               | `-m`      | `--format json`                         | `--agent` with no tools  | `--dir`                                                         |
| Grok 1.0.77              | `-p`                | `-m`      | `--output-format json`, `--json-schema` | `--permission-mode plan` | `--cwd`                                                         |
| Cursor CLI 2026.11.10    | `-p` with `--trust` | `--model` | `--output-format json`                  | `--mode plan`            | `--workspace`                                                   |

Codex, Gemini CLI and agy are held out of the shipped table for now. Each of their one-shot
runs carried the user's home-level instruction file (`~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md`),
and none has a per-run switch that leaves it out while keeping the login (measured 2026-12-09). They
return once the launcher can start an agent with its login and none of the user's customizations
([the issue](../issues/2026-12-09-a-one-shot-call-through-codex-gemini-cli-or-agy-carries-the-users-own-instruction-files.org)).

An agent with no row, or with no non-interactive mode, cannot serve one-shot calls. The call fails
with `no_one_shot_mode`, and the caller treats that as it treats any failure. For strategy 4 the
read-back goes on with strategies 1-3.

### Outputs

On success, the call returns:

- the answer: the text, or the parsed JSON value;
- the agent and its version;
- the model that answered;
- the account, as its registry id and never a secret;
- the latency;
- the usage, as the harness reports it.

On failure, it returns one of these typed failures, each with a short message:

| Failure            | When                                                                                                        |
| ------------------ | ----------------------------------------------------------------------------------------------------------- |
| `timeout`          | The deadline passed before an answer. The process group is killed.                                          |
| `no_fast_model`    | The table has no `fast` model for the agent and its version (`no_tier_model` for another tier).             |
| `no_one_shot_mode` | The agent has no row in the one-shot table, or no non-interactive mode.                                     |
| `no_account`       | The launch found no account for the principal (none stored, all refused or limited).                        |
| `harness_failed`   | The agent exited, or was killed, without an answer: a non-zero exit, an empty or truncated output, a crash. |
| `invalid_answer`   | `answer = json`, and the answer does not parse or does not match the schema. The raw text is kept.          |
| `error`            | Any other failure, with its cause.                                                                          |

The caller decides what a failure means. Strategy 4 logs the failure, and the read-back goes on
without its corrections. The router's handling of a failure is in
[CKR-AREQ1](External-Conversation-Routing.md#ckr-areq1-one-routing-call-sends-a-new-conversation-to-the-manager-or-to-web-chat); this spec adds none. Nothing in an answer chooses an account, a model, a
workspace, a profile or a permission: the library returns the answer and does nothing else with it.

## Where it runs

The harness and its logins are on the user's own device, so a one-shot call runs on the user's own
client or local daemon, as that user. A hub does not run harnesses: a hosted server places agent
sessions on executors and never runs them itself
([Hosted-Tenant-Isolation.md → Hosted session placement](Hosted-Tenant-Isolation.md#hosted-session-placement)).

- **Strategy 4** runs where the dictation is transcribed: the desktop hold-to-talk, the Electron app
  or the local daemon.
- **The router.** The call runs on the client that sends the message, or on its local daemon. The
  hub only records the result and its reason with the new conversation. It takes the client's
  choice as a destination hint only, and it still applies the normal workspace, account and consent
  rules
  ([External-Conversation-Routing.md → CKR-AREQ3](External-Conversation-Routing.md#ckr-areq3-the-router-never-decides-anything-but-the-destination)).
  A warm harness on one of the user's executors, placed by the hub, was not chosen: it adds the
  placement's latency, and it needs an executor that is up when the user types.
- **A client that cannot call.** A client with neither a daemon nor a harness, such as a browser
  alone, cannot make a harness call. What the router does then is in CKR-AREQ1.

_Approved 2026-12-08 by ZK (one-shot calls through the harness, warm sessions, client-side router)._

## Latency

A harness's own start-up is in every cold call. It was timed on 2026-12-08 on xps-nixos, a quiet
x86-64 Linux workstation (load 3-4 of 12 cores), one run at a time, 20 runs per harness. Each
harness was pointed at a local stub endpoint that answers at once, so the figures are the harness's
own cost with no model time. Each launch used a fresh home and an empty working directory under
`/tmp`, removed afterwards, and a closed standard input:

| Harness                                | Spawn → first request, p50 (p90) | Spawn → exit with the answer, p50 (p90) |
| -------------------------------------- | -------------------------------- | --------------------------------------- |
| Claude Code 2.1.322                    | 0.35 s (0.40 s)                  | 0.39 s (0.43 s)                         |
| Codex CLI 0.167.1                      | 0.35 s (0.39 s)                  | 0.53 s (0.57 s)                         |
| Antigravity (agy) 1.5.18, API-key mode | 0.39 s (0.41 s)                  | 0.66 s (0.71 s)                         |
| OpenCode 1.19.5                        | 2.28 s (2.39 s)                  | 2.90 s (3.05 s)                         |
| Gemini CLI 0.68.0                      | 3.88 s (4.04 s)                  | 3.92 s (4.09 s)                         |

A first timing on m4, a loaded 16-core Apple silicon workstation (load 11-13, one run each, standard
input left open), was slower: Claude Code 1.38 s, OpenCode 1.69 s, Codex 2.57 s, Gemini 4.20 s to
exit. Part of that was the open standard input ([The launch](#the-launch)).

Before any model time, Claude Code, Codex and agy start within strategy 4's 800 ms and the router's
2 s; OpenCode and Gemini CLI fit neither. The model's own time comes on top.

**Real calls through today's launch.** The same host made 20 real calls per agent through
`ah <agent> --non-interactive`, with the launch's own account selection, a closed standard input and
an empty working directory, on 2026-12-08 (`ah` 0.6.22; Claude Code on `haiku`, agy on
`gemini-4-hydrogen-low`, OpenCode on its default model; the host has no stored Codex or Gemini CLI
account). Each launch was sandboxed and its requests went through the remote capture proxy. Times
from spawn, p50:

| Agent       | `ah` set-up done | First upstream connection | Last upstream connection | Exit with the answer |
| ----------- | ---------------- | ------------------------- | ------------------------ | -------------------- |
| Claude Code | 1.89 s           | 2.28 s                    | 4.71 s                   | 7.12 s               |
| agy         | 1.87 s           | 2.34 s                    | 4.79 s                   | 7.72 s               |
| OpenCode    | 2.00 s           | 4.33 s                    | 4.33 s                   | 8.22 s               |

So a call through today's one-shot launch takes 7-8 s, against a harness start-up of 0.4-0.7 s for
the first two. About 1.9 s goes to `ah`'s set-up before the agent starts (account selection, the
sandbox, the capture relay) and 2.4-3.8 s to the time between the last upstream connection and the
exit. The figures name connections, not requests, so the model's own time is inside the span
between the first and last connection and is not separated from the harness's other requests. All
60 calls answered. Neither budget is met through this path as it is; a warm session pays the set-up
once per session, not per question. The tools, the stub and the records are kept in VUC's evidence.

**Warm sessions.** A cold call pays its harness's start-up on every question, and with the model's
time added a cold call may miss either budget, so a caller may keep a
**warm one-shot session** instead. This is one long-lived non-interactive process of the same
harness, launched the same way, that takes one question per turn over the harness's own
multi-turn non-interactive input. Claude Code's `--input-format stream-json` is an example. It is
still the harness, so it is not impersonation. The same timing showed Claude Code's first turn
0.36 s after spawn on xps-nixos, and the next 19 turns taking 0.058 s each (p50, at most 0.074 s).

- A warm session is per user, agent and purpose. It is started when the surface that will need it
  opens: dictation turned on, or the new-conversation input shown. It ends after
  `warm_idle_s` without a question (default 300 s, initial value).
- Its account is chosen when it starts. It is chosen again when a session restarts, for example after
  a limit.
- **Calls must stay independent.** A turn in a warm session sees the earlier turns. A warm session
  therefore uses the harness's own fresh-thread command before each question where the harness has
  one. Otherwise it restarts after `warm_max_turns` questions (default 20, initial value). T7b
  measures which harnesses offer a fresh thread, and whether an answer drifts with the earlier
  turns, for example a router answer after a run of web-chat answers.
  Measured so far: Claude Code 2.1.322's stream-json input takes `/clear` as a fresh thread. It is
  answered locally, with no request, in about 0.02 s, and the next question's request holds none
  of the earlier turns (xps-nixos, 2026-12-09). The per-agent table names the command
  (`fresh-thread`).
- A warm session is launched with `ah <agent> --no-record`, with the harness's multi-turn mode
  after `--`: a recorded launch gives the agent no input from a pipe, and `--non-interactive` needs
  the question at launch.
- A harness with no multi-turn non-interactive input has only cold calls.

_Approved 2026-12-08 by ZK (one-shot calls through the harness, warm sessions, client-side router)._

## A pinned endpoint

A caller may pin an endpoint, such as the operator's inference node, in two ways:

- through a harness that supports the endpoint itself, such as OpenCode's provider configuration or
  an agent's own custom base-URL setting. The call launches that harness with that setting;
- through [the direct path](#a-direct-path-for-a-configured-provider), when the endpoint is the
  user's own `[[llm-provider]]`.

Agent Harbor never presents a harness's subscription credential to an endpoint.

## A direct path for a configured provider

The operator, 2026-12-08 (relayed by voice-mgr): "I guess it's
reasonable to support a faster path where we make the request if an LLM provider URL is configured.
Do we already have an LLM client crates for OpenAI and Anthropic style APIs? We probably have such
code in the proxy, right?" _Approved 2026-12-08 by ZK (One-Shot-LLM-Calls, final)._

**When it applies.** Only when the caller's configuration explicitly names a `provider`
(`contextual_pass_provider`, `[router] llm-provider`); the harness path is the default. The
`provider` is an `[[llm-provider]]` entry
([Configuration.md → LLM Provider Presets](Configuration.md#llm-provider-presets)) with its own URL
and its own key. That is the user's own endpoint, such as an inference node or their own API key,
not a harness's subscription. Agent Harbor then sends the request itself, with no harness. This is
not impersonation: it is the user's provider, called as that provider documents. Without a
`provider`, the call launches the harness, which is the only path for subscription accounts.

**What it does.** One request in the provider's API style (Anthropic Messages, OpenAI Chat
Completions or OpenAI Responses, as the entry says), with no tools. The model is the entry's model,
or the call's model name. For `answer = json`, the request uses the provider's structured-output
option where it has one, and the answer is validated against the schema as on the harness path.
The deadline cancels the request (`timeout`), and the failures are the same, except that
`no_one_shot_mode` cannot occur and `harness_failed` becomes `error`. It has no warm session and
needs none, because there is no process to start.

**Capture and usage.** The request goes through the LLM API proxy's explicit route, the same one a
launch pinned to an `[[llm-provider]]` uses
([LLM-Request-Capture.md → Explicit proxy/configuration override path](LLM-Request-Capture.md#explicit-proxyconfiguration-override-path)).
The usage record, the role `auxiliary` and the Auxiliary calls list are therefore the same as on
the harness path.

**What exists, and what it reuses.** There is no standalone LLM client crate. At agents
`5939945037ae`:

- `crates/llm-api-proxy` has the request and response types and their converters. The Anthropic
  and OpenAI Chat types come from the `anthropic-ai-sdk` (0.2) and `async-openai` (0.29) crates it
  depends on. Its own Responses types are in `openai_responses_types.rs`. The converters between
  them are in `converters/` (`anthropic_to_openai.rs`, `openai_to_anthropic.rs`,
  `anthropic_to_responses.rs`, `responses_to_*`). It forwards to its backends with `reqwest`, behind
  a circuit breaker (`backends/backend.rs`).
- `crates/ah-voice` has an OpenAI-style audio HTTP client (`http_backends.rs`), for speech only.

The direct path reuses the proxy's types, not a new client. A small client module that builds one
request from those types and reads one answer is factored out of `llm-api-proxy`, so that the proxy
and the one-shot library share it. This is done together with the proxy's maintainers.

## Usage and the auxiliary calls view

Each call is captured as its launch is
([LLM-Request-Capture.md → LRC-AREQ1](LLM-Request-Capture.md#lrc-areq1-every-request-yields-one-usage-record-live-in-every-proxy-mode)),
with the role `auxiliary`. The record also carries the principal, the account, the agent, the
model, the `purpose` and the `context`. It counts against the principal's usage and the account's
limits like any request.

The [LLM Request Viewer](WebUI-PRD.md#llm-request-viewer) gains an **Auxiliary calls** list. It
shows the one-shot calls that belong to no task session, filterable by purpose
(`voice.contextual_pass`, `router.conversation_kind`, …). Each row shows the call's time, account,
agent, model, latency and outcome (answered, or the failure). Failed router calls are listed too
(`timeout`, `no_one_shot_mode`, `harness_failed`, …), so the operator can see how often Auto
routes. A call whose `context` names a session or
conversation also appears there as an auxiliary request. _The Auxiliary calls list: approved
2026-12-07 by ZK (auxiliary calls view)._

## The library

The library is a Rust crate, `ah-llm-oneshot` (name proposed). It has one async entry point that
takes the inputs above and returns the result or a typed failure, and it optionally keeps warm
sessions. It runs `ah <agent> --non-interactive` as a process, so the account selection and the
capture are the launch's own (`crates/ah-agents/src/one_shot.rs` recognises one-shot launches; it
does not launch them). The local daemon and the desktop voice pipeline link it.

Its tests launch the real installed harnesses against the LLM API proxy's scenario mock. That mock
stands in for the provider and is the only mock. The tests cover the account selection and the
selection policy, each failure, the kill at the deadline, the scratch directory, and a warm
session's restart.

## Cross-References

- [Voice-Transcription.md → Correction Strategies](Voice-Transcription.md#correction-strategies):
  strategy 4, the first caller.
- [External-Conversation-Routing.md → CKR-AREQ1](External-Conversation-Routing.md#ckr-areq1-one-routing-call-sends-a-new-conversation-to-the-manager-or-to-web-chat):
  the conversation-kind router, the second caller.
- [CLI/direct-launchers.md](CLI/direct-launchers.md), [Model-Selection.md](Model-Selection.md),
  [Credentials-Management.md → Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy),
  [LLM-Request-Capture.md](LLM-Request-Capture.md).
