---
title: Agent Question Automation & Test Design
status: Draft
last_updated: 2026-06-30
---

# Agent Question Automation & Test Design

## Summary

Several capabilities — most importantly the Manager Agent replying to an agent's question
([`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making and Autonomy) and the
human Input-Required flow — depend on a third-party agent **asking the user a question** and
Agent Harbor **answering it**. To test these end-to-end with _real agent software_, the test
infrastructure must be able to (a) make a real agent ask a question on cue, and (b) detect
that question and drive the answer deterministically.

Today the scenario format can script tool calls, permission requests, and edits, but it has
**no first-class way to make an agent ask a free-form / multiple-choice question** the way
Claude Code's `AskUserQuestion` tool, Codex's approval prompts, or other agents' question
mechanisms do — nor to validate that we can automate the answer in each agent. This spec
defines:

1. A new **`agentQuestion`** scenario event, translated to each supported agent's
   agent-specific question mechanism.
2. A **third-party-agent TUI question model** that detects an on-screen question and drives
   it by simulating user input, for agents that ask via their terminal UI rather than a
   structured protocol.
3. The **test design** for validating question automation across all supported agents and for
   the multi-session Manager-reply integration tests that build on it.
4. The treatment of a **synchronous blocking `agentQuestion` as a first-class category**
   (distinct from an async feedback request), the **`--auto-answer`** answering-policy knob
   that governs whether Agent Harbor answers it automatically (via the Manager) or asks a
   human, and the **human fallback** (inline activity-feed card + inbox-on-stop) when a
   category is not auto-answered.

This is a test-design spec in the spirit of
[`tests/unified-e2e/Unified-E2E-Test-Design.md`](../../tests/unified-e2e/Unified-E2E-Test-Design.md)
and [`tests/fleet-e2e/Fleet-E2E-Test-Design.md`](../../tests/fleet-e2e/Fleet-E2E-Test-Design.md),
and follows the principles in
[`docs/contributors/Designing-Automated-Tests.md`](../../docs/contributors/Designing-Automated-Tests.md).

## Goals

- Add an `agentQuestion` event to the [Scenario Format](Scenario-Format.md) that abstractly
  describes a question the agent should ask, with the expected automated answer.
- Translate `agentQuestion` to each supported agent's concrete question mechanism (tool call,
  approval prompt, TUI dialog) and automate the answer per agent.
- Build a third-party-agent TUI model that can **detect an on-screen question** and **drive it
  correctly** via simulated input, validated per agent.
- Define the layered tests (scenario-unit → mock-agent → real-agent matrix) and the
  multi-session Manager-reply integration tests, reusing existing harnesses.

## Non-Goals

- The Manager's answer _policy_ (when/whether it answers) — that is in
  [`Manager-Agent.md`](Manager-Agent.md) and its milestones; this spec covers the _mechanism
  and its tests_.
- The full scenario-format ACP extension backlog — tracked in
  [`Scenario-Format.status.md`](../Scenario-Format.status.md); this spec adds only the
  `agentQuestion` event and its per-agent automation.

## Synchronous Blocking Questions vs. Async Feedback Requests

Agent Harbor has **two distinct interaction shapes** that this spec is careful to keep apart.
They look superficially similar (both surface a question to a human) but differ in the single
most important dimension — **whether the agent keeps working while it waits**:

- **Async feedback request.** Our own first-class REST resource
  (`CreateFeedbackRequest` / `RespondToFeedbackRequest` in
  `crates/ah-rest-api-contract`). The agent **opens** the request and **keeps working** on
  other parts of the plan; the human (or the Manager) answers **at leisure** and the answer is
  applied when it arrives. Nothing is blocked. This is the "Continue while asking the user for
  async feedback" action in [`Manager-Agent.md`](Manager-Agent.md) §Manager Decision-Making.

- **Synchronous blocking agentQuestion.** A third-party agent asks the user a question through
  its **own** mechanism (Claude `AskUserQuestion`, Codex `request_user_input`, Gemini
  `ask_user`, ACP `session/request_permission`, a TUI y/n prompt, …) and **blocks its own
  turn** until answered. The agent makes **no further progress** until an answer is delivered.
  This is a first-class category in its own right — **not** a feedback request — even though we
  reuse the same park/resume plumbing to carry it.

**The park/release mechanics (shared machinery, distinct category).** A synchronous blocking
question parks the session exactly like any other awaiting-input point:

1. The session emits `SessionAwaitingInput` (see [`Session-Lifecycle.md`](Session-Lifecycle.md))
   and blocks. If the session later stops / goes dormant it is routed to the inbox like any
   other session that "ended its turn awaiting user action" (see §Human Fallback below).
2. The question is released **only** by delivering an answer through the single
   [`Session::deliver`](Session-Lifecycle.md) entry point — the same path a human answer, a
   Manager answer, or a resumed-dormant delivery all use. `deliver` pushes to a `Live` session
   or restores+resumes a `Dormant` one; the resumed agent consumes the answer and its turn
   continues.

This spec **reuses** that machinery rather than adding a parallel one, but it treats the
blocking question as its own taxonomy entry so that the answering policy (`--auto-answer`,
below), the human fallback UI, and the analytics can reason about it distinctly from async
feedback. Earlier drafts folded `agentQuestion` onto the async feedback machinery; that
conflation is corrected here.

> **Contract event (landed in M4).** The first-class timeline event for a live blocking
> question is `SessionEvent::AgentQuestion` (in `crates/ah-rest-api-contract`), carrying the
> originating **request id**, the **question kind** (`free_form` | `single_choice` |
> `multi_choice` | `confirmation`), the **prompt**, and the **options** (mirroring the
> `agentQuestion` event fields below). Production parks the session by emitting it alongside
> the generic `SessionAwaitingInput` (correlated by the same request id) via
> `Session::await_question`, and releases it only by delivering an answer through
> `Session::deliver`. The inline human-answer card (§Human Fallback) and the analytics key
> off this event. Landed in
> [`Agent-Question-Automation.milestones.org`](Agent-Question-Automation.milestones.org) M4.

## Answering Policy: the `--auto-answer` Knob

Whether Agent Harbor **automatically answers** a blocking question (or an approval gate, or an
async feedback request, or makes a product decision) on the user's behalf — instead of asking a
human — is controlled by a **single knob**, `--auto-answer`, that takes a **set** of category
values. The knob is the user-facing surface over the Manager's internal
[`ConsentBoundary`](Manager-Agent.md#manager-decision-making-and-autonomy)
(`crates/ah-manager-agent/src/decision/boundary.rs`), which until now was not wired to any
config / CLI / REST surface.

### Category values

Comma-separated, extensible, with two shortcuts:

| Value               | Meaning                                                                             |
| ------------------- | ----------------------------------------------------------------------------------- |
| `questions`         | Synchronous `agentQuestion`s the agent asks (free-form / choice).                   |
| `permissions`       | Tool/approval gates — ACP `request_permission`, policy gates, sudo-style approvals. |
| `feedback`          | Async feedback requests (`CreateFeedbackRequest`).                                  |
| `product-decisions` | The Manager decides an open product question itself rather than waiting.            |
| `all`               | Shorthand for the full set (every category above enabled).                          |
| `none`              | Shorthand for the empty set (no category auto-answered).                            |

### Mapping onto `ConsentBoundary`

The resolved set is compiled into a `ConsentBoundary` and fed into `DecisionFramework::decide`:

| Category                           | `ConsentBoundary` flag   |
| ---------------------------------- | ------------------------ |
| `questions` **or** `permissions`   | `allow_answer_blocking`  |
| `feedback`                         | `allow_async_feedback`   |
| `product-decisions`                | `allow_product_decision` |
| _(always, independent of the set)_ | `allow_continue = true`  |

`all` sets every flag; `none` sets all three gated flags `false` while leaving
`allow_continue = true` — i.e. even with `--auto-answer none` the Manager may still urge the
implementer to continue / steer it (the safest action), but it will **not** answer questions,
approve gates, resolve feedback, or make product decisions on the user's behalf. `questions` and
`permissions` both map to `allow_answer_blocking` because both are synchronous, blocking gates
released the same way (`Session::deliver`); they are kept as **separate knob values** so a user
can reason about them independently even though today they share one boundary flag (a future
`ConsentBoundary` split can separate them without changing the knob's surface).

### Surfaces (standard precedence chain)

Documented per [`Configuration.md`](Configuration.md) conventions; the value is a set of enum
strings across all four surfaces:

- **CLI**: `--auto-answer <comma-set>` (e.g. `--auto-answer questions,permissions`).
- **Env**: `AH_AUTO_ANSWER` (e.g. `AH_AUTO_ANSWER=all`).
- **TOML**: `[manager] auto-answer = ["questions", "permissions"]`.
- **REST**: per-task `{ "manager": { "autoAnswer": ["questions", "permissions"] } }` on
  `CreateTaskRequest` (serde default).

Precedence is the standard chain (CLI flags > `AH_*` env > repo-user > repo > user > system).
As with every precedence-participating option, the CLI flag is `Option<Vec<…>>` (no clap
`default_value`) and the **default is applied after the layers merge** — see the
engine-derived default below.

### Engine-derived default

The default set is **derived from the resolved execution engine**, applied **after** engine
resolution (never as a clap default):

- Engine ∈ {`agent-harbor`, `manager-harness`} → default **`all`** (the orchestrated engines
  run a Manager, so auto-answering every category is the expected long-horizon behavior).
- Engine = `native` → default **`none`** (raw agent passthrough; a human answers unless the
  user opts in).

Because `ah task` / `ah implement` / `ah plan` / `ah research` now default their engine to
`agent-harbor` (see [`CLI.md`](CLI.md) and [`Configuration.md`](Configuration.md)), those
commands default to `--auto-answer all`. `ah agent start` and the direct `ah <agent>` launchers
keep the `native` engine (and therefore `--auto-answer none`) unless `--task-executor` is given.

### Interaction with the autonomy curve

`--auto-answer` is the **hard capability gate** — it decides _whether_ a category may be
auto-answered at all. The [`AutonomyCurve`](Manager-Agent.md#autonomy-bias)
(`crates/ah-manager-agent/src/decision/autonomy.rs`) remains the orthogonal **timing
refinement**: even when a category is enabled, the curve may still **defer early** (answer only
after a configured elapsed time). A category **not** in `--auto-answer` is never auto-answered
regardless of the curve. The two compose: `--auto-answer` opens the door; the curve decides
_when_ to walk through it.

## Human Fallback: Inline Card + Inbox-on-Stop

When a blocking question's category is **not** in `--auto-answer` (so Agent Harbor will not
answer it automatically), the question must reach a human:

- **Inline interactive card in the activity feed/timeline.** The question is rendered as an
  **inline, answerable card** in the agent activity timeline — both WebUI
  ([`WebUI-PRD.md`](WebUI-PRD.md)) and TUI ([`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md)).
  Visually distinct from an async feedback card because **the agent is stopped** (blocked on
  this answer), not merely "still working with a question open". The human answers **in place**;
  on submit, the answer is delivered through [`Session::deliver`](Session-Lifecycle.md) and the
  agent unblocks and continues. The card keys off the proposed `SessionEvent::AgentQuestion`.
- **Inbox-on-stop.** If the session **stops / goes dormant** on an unanswered blocking
  question, it is routed to the **Input-Required inbox** exactly like a session whose agent
  "ended its turn awaiting user action" — reusing the `SessionAwaitingInput` → blocked-bucket /
  `WebUiInbox` sink path in [`Notification-Routing.md`](Notification-Routing.md) and the
  Input-Required inbox in [`WebUI-PRD.md`](WebUI-PRD.md). The blocked question sorts into the
  **blocked (agent stopped)** bucket, ahead of async feedback requests. Answering it from the
  inbox delivers through the same `Session::deliver` path (resuming the session if dormant).

This is the human half of the same mechanism the Manager uses when a category **is** in
`--auto-answer`: the answer transport (`Session::deliver`) and the originating request's
lifecycle (reaching `Answered`) are identical; only the **answerer** (human vs. Manager)
differs.

## Question Taxonomy (grounded in the agents' real tools)

A survey of the supported agents' actual question tools (captured request fixtures + the
`third-party/` source clones) shows the design must cover a real spread of shapes, not a
single one. The richest tools (Gemini CLI's `ask_user`, Claude Code's `AskUserQuestion`) ask
**several questions at once**, each with **typed options that carry labels + descriptions**
(Claude also a **`preview`** artifact); others are a single question with bare string options
(Cline `ask_followup_question`), schema-driven elicitation (Goose), approval-only
(ACP `session/request_permission`, OpenCode/Continue policy gates), or pure free-form/TUI
(Aider). Observed feature spread:

| Mechanism (file evidence)                                                                                  | Multi-Q       | Kinds                                               | Option fields                                                                              | Answer transport                                               |
| ---------------------------------------------------------------------------------------------------------- | ------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------ | -------------------------------------------------------------- |
| Claude Code `AskUserQuestion` (captured fixture `crates/ah-tui/agent-requests/claude-code/*/request.json`) | 1–4           | single/**multi**-choice; free-form via auto-"Other" | `label`, `description`, **`preview`** (single-select), `header`, recommended-by-convention | structured tool result / TUI                                   |
| OpenAI Codex `request_user_input` (fixture `agent-requests/codex/*/request.json`, Plan-mode)               | 1–3           | single-choice; free-form via auto-"Other"           | `id`, `label`, `description`, `header`                                                     | structured tool result / TUI keystrokes                        |
| Gemini CLI `ask_user` (`gemini-cli/.../tools/ask-user.ts`, `confirmation-bus/types.ts`)                    | 1–4           | `choice` (single/**multi**), `text`, `yesno`        | `label`, `description`, `header`, `placeholder`                                            | structured (confirmation bus)                                  |
| Cline `ask_followup_question`/`ask_question` (`cline/sdk/.../tools/schemas.ts`)                            | 1             | single-choice + free-text fallback                  | bare strings (no id/desc)                                                                  | structured tool result (option # or text)                      |
| Goose elicitation + tool-confirmation (`goose/.../message.rs`)                                             | schema fields | schema-form free/enum; approval                     | JSON-schema `enum` (no desc)                                                               | structured MCP/ACP (`Accept(json)`/`Decline`/`Cancel`)         |
| ACP `session/request_permission` (vendored `client.rs`)                                                    | 1             | approval only                                       | `optionId`, `name`, `kind` ∈ allow/reject × once/always                                    | structured JSON-RPC outcome                                    |
| Continue / OpenCode(Go) policy gates                                                                       | —             | boolean approval                                    | n/a                                                                                        | structured bool; clarifying questions are plain assistant text |
| Aider `confirm_ask`/`prompt_ask` (`aider/io.py`)                                                           | 1             | y/n; free-form                                      | n/a                                                                                        | **TUI only**                                                   |

Key facts the event must respect: only **Claude/Gemini** support multi-select; only **Claude**
carries an option **preview/example**; **`id`** exists on Codex/ACP options but Claude keys
answers by question text and Cline by option index; **no agent** has an explicit
"recommended/default" _field_ (it's a label convention, except ACP's `*_always` "remembered"
kinds); confirmation/approval is a _distinct structured form_ (ACP `request_permission`, Goose
ToolConfirmation, boolean gates); and several agents (Continue, OpenCode, Aider) have **no
structured question-with-options channel** at all.

## The `agentQuestion` Scenario Event

`agentQuestion` is an objectively-described timeline event: "at this point the agent asks the
user one or more questions." It is **agent-agnostic** and is translated to each agent's
concrete mechanism at playback; unsupported features degrade per the capability table below.

```yaml
agentQuestion:
  answeredBy: manager # human | manager (default human)
  timeoutMs: 30000 # optional: how long to wait for the question to appear
  questions: # 1..4 (richest agents ask several at once; most ask one)
    - id: auth_method # optional stable id (Codex/ACP use ids; else keyed by prompt)
      prompt: 'Which auth method?' # required
      header: 'Auth method' # optional short chip label (<=12 chars)
      kind: single_choice # free_form | single_choice | multi_choice | confirmation
      placeholder: '...' # optional (free-form hint; Gemini)
      options: # required for *_choice; each:
        - id: jwt # optional
          label: 'JWT' # required
          description: 'Stateless; good for APIs' # optional (Claude/Codex/Gemini set it)
          preview: '...' # optional example/artifact (Claude only; single-select)
          recommended: true # optional; rendered per-agent (convention: first + "(Recommended)")
      expectedAnswer: { optionIds: [jwt] } # the answer the harness automates + asserts
```

`expectedAnswer` is one of: `{ text: "…" }` (free-form), `{ optionIds: [...] }` /
`{ optionLabels: [...] }` (choice; a list even for single-select), or `{ confirm: true|false }`
(confirmation). It both drives the automated answer and lets the test assert the agent
received and acted on it.

The event maps onto existing scenario machinery rather than a parallel one: it is scripted
through the **LLM API Proxy** (the scripted LLM response instructs the real agent to invoke
its question mechanism) or via **`mock-agent`** (which emits the corresponding ACP request).
The _answer_ flows through the same delivery path real answers use —
[`Session::deliver`](Session-Lifecycle.md) — so the test exercises the production path, not a
bespoke one. `confirmation`-kind questions map to the agent's approval mechanism and reuse the
existing `agentPermissionRequest` modeling for pure ACP `request_permission` flows
([`Scenario-Format.md`](Scenario-Format.md)); `agentQuestion[kind=confirmation]` is the
agent-agnostic surface over them.

## Per-Agent Mapping & Capability Degradation

The translation layer maps `agentQuestion` to each agent's mechanism, **degrading
unsupported fields** rather than failing, and records the degradation so tests assert the
right thing per agent:

| Agent                    | Maps to                                      | Degradation when translating                                                           |
| ------------------------ | -------------------------------------------- | -------------------------------------------------------------------------------------- |
| Claude Code              | `AskUserQuestion`                            | full fidelity (multi-select, description, `preview`, header, 1–4 questions)            |
| Gemini CLI               | `ask_user`                                   | full except `preview` dropped; `recommended` → label convention                        |
| Codex                    | `request_user_input`                         | single-select only; `preview` dropped; ≤3 questions; uses option `id`                  |
| Cline                    | `ask_followup_question`                      | options collapse to bare strings (label only); single question; no multi-select        |
| Goose                    | elicitation / tool-confirmation              | choices via JSON-schema `enum`; descriptions dropped; confirmation → tool-confirmation |
| ACP `request_permission` | confirmation only                            | non-confirmation kinds N/A; options → allow/reject × once/always                       |
| Continue / OpenCode(Go)  | policy gate (confirmation) or assistant text | choice/free-form answered via chat-text reply; no option metadata                      |
| Aider                    | `confirm_ask` / `prompt_ask` (TUI)           | confirmation + free-form only; **TUI-driven answer**                                   |

Two answer transports exist and the harness picks per agent/runtime (mirroring the
per-agent transport policy in [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)):

- **Structured (ACP / tool result)** — when the agent asks via a tool/permission request, the
  answer is delivered as the structured result. This is the cleanest path and is preferred
  where the agent supports it.
- **TUI-driven** — when the agent only renders the question in its terminal UI, the answer is
  delivered by **simulating user input** through the recorder's `inject_message` PTY channel
  ([`ah-agent-record.md`](ah-agent-record.md)). This requires the TUI question model below.

## Third-Party-Agent TUI Question Model

For TUI-driven agents, the harness needs more than byte capture: it must **recognize that a
question is on screen** and **drive it correctly**. This extends the existing native-TUI
parsing (the `native_tui_*` harness) with a question-detection model:

- **Detection** — from the vt100 screen model, recognize the agent's question UI (prompt text,
  the option list, the selection cursor, the input field) per agent. Each agent gets a small
  recognizer describing its question layout, validated against recorded real output.
- **Driving** — given the recognized question and the `expectedAnswer`, compute and inject the
  exact keystrokes (arrow/enter for choice lists, typed text + enter for free-form, y/n for
  confirmation) via `inject_message`, then confirm from the updated screen model that the
  selection took effect.
- **Robustness** — the model must tolerate redraws, scrolling option lists, and partial
  repaints; detection is on the settled screen state, and driving re-reads the screen after
  each input to confirm progress (no blind keystroke sequences).

This model is the reusable primitive that makes "automate the answer in each supported agent"
testable, and it is exactly what a real Manager-reply flow exercises in production when the
agent asks via its TUI.

## Test Design

Following [`Designing-Automated-Tests.md`](../../docs/contributors/Designing-Automated-Tests.md)
(lowest layer first, higher-layer coverage non-negotiable, deterministic by default):

### Layer 1 — scenario-format unit tests

`crates/ah-scenario-format/` — parse/validate `agentQuestion` (kinds, options required for
choice kinds, `expectedAnswer` shape, `answeredBy`). Reject malformed events.

### Layer 2 — translation + TUI-model unit tests

- Per-agent translation: `agentQuestion` → the agent's question mechanism (argv/tool/prompt),
  asserted without launching a real agent (mock-agent / scripted proxy response).
- Per-agent TUI recognizer: feed recorded real screen output (golden fixtures) and assert the
  model detects the question and computes the correct keystrokes. This is a pure function over
  the vt100 model — cheap and deterministic.

### Layer 3 — real-agent matrix (the core deliverable)

A parametrized cell `(agent ∈ {claude, codex, opencode, gemini, goose, …})` running a
canonical scenario: the agent asks an `agentQuestion`, the harness detects it (structured or
TUI-driven), automates the `expectedAnswer`, and the test asserts the agent received the
answer and continued. Lives under
[`tests/e2e-tests/acp-client-runs-scenario/`](../../tests/e2e-tests/acp-client-runs-scenario/)
as a new `agent_question_matrix_*.rs` group, reusing the LLM API Proxy (mock **only** the LLM)
so the real agent binary runs. Per-agent quirks (e.g. agents that only render in the TUI) are
documented in the matrix like the existing quirks table.

### Layer 4 — multi-session Manager-reply integration tests

Multi-session scenario files driving the **whole interaction** with real agent software:

1. A real implementation agent runs and, on cue, asks an `agentQuestion` (`answeredBy:
manager`), parking its session (`SessionAwaitingInput`).
2. The real Manager session is surfaced the awaiting-input session and composes an answer
   (per [`Manager-Agent.md`](Manager-Agent.md)).
3. The answer is delivered through [`Session::deliver`](Session-Lifecycle.md) — resuming the
   session if it went dormant — using the structured or TUI-driven answer transport.
4. Assertions: the agent received the Manager's answer and continued; the originating question
   reached `Answered`; `SessionResumed` recorded `deliverer = Manager`; the
   [prevented-halts](Prevented-Halts-Metric.md) processor counted exactly one prevented halt.

These reuse the multi-session scenario support and the delivery harnesses
(`LocalTaskHarness` / `AcpClientHarness`) rather than a bespoke driver, and they are the
higher-layer coverage for the Manager Decision-Making initiative. Mock **only** the LLM (and, where the
Manager uses one, its model); every other component runs for real.

### Layer 5 — Manager-stream golden-snapshot E2E for auto-answering (the load-bearing coverage)

The definitive test of the auto-answering feature drives a **real third-party agent** with a
scenario file and mocks **only** the LLM API (the LLM API Proxy), while using the scenario's
`role: manager` stream (already supported by
[`Scenario-Format.md`](Scenario-Format.md); see `crates/ah-scenario-format/src/lib.rs` and
`crates/llm-api-proxy/src/scenario/mod.rs`) to script the Manager's LLM turn:

1. A real agent runs and, on cue, asks an `agentQuestion` that parks the session
   (`SessionAwaitingInput` → the proposed `SessionEvent::AgentQuestion`).
2. The mock LLM server for the **manager stream** receives the Manager's **full assembled
   prompt** for that question. The scenario's manager request entry is a **golden snapshot**:
   the test asserts the assembled prompt (context injection, consent boundary, autonomy bias,
   the question and its options) is byte-for-byte correct. This closes the "we never checked
   what prompt the Manager actually gets" gap.
3. The scripted **manager response** drives the `ManagerAction` that answers the question; the
   answer is delivered through `deliver_manager_decision` → [`Session::deliver`](Session-Lifecycle.md).
4. The **same real agent** consumes that answer and **continues** to the next scenario events.

Two modes are run per scenario:

- **(a) auto-answer OFF for the category** (`--auto-answer` excludes the question's category):
  the test executor **simulates the human's answer** via the human answer path (the inline-card
  submit → `Session::deliver` seam of §Human Fallback) and asserts the real agent unblocks and
  continues. The Manager is **not** consulted.
- **(b) auto-answer ON for the category** (`--auto-answer` includes it): the test asserts the
  **manager-prompt golden matches** AND the real agent continues after the Manager-composed
  answer lands.

**What this adds over the current M2/M3 tests (candid gap note).** The existing AQA M2/M3 tests
are real-agent E2E and are valuable, but they cover a **narrower** slice than Layer 5:

- M2 (`agent_question_matrix_confirm.rs`) drives only the **confirmation/permission** shape
  (ACP `session/request_permission`) and answers the real agent **via the harness's permission
  handler** — not via a Manager LLM decision. It does not exercise free-form/choice questions
  end-to-end against a real agent (those stay at the M1 pure-function layer), and it does not
  involve the Manager at all.
- M3 (`manager_reply_multi_session_e2e.rs`) does route through the real Manager and asserts the
  prevented-halt count, but the Manager's decision is a **scripted confirmation answer**; it
  **does not golden-snapshot the Manager's assembled prompt**, and it does not run the
  auto-answer OFF ↔ ON matrix against the same scenario.

Layer 5 is therefore the load-bearing verification for the `--auto-answer` feature: it
golden-snapshots the assembled manager prompt, runs both auto-answer modes over the **same**
real-agent scenario, and asserts the inline human-answer path and the Manager path both unblock
the same real agent. See
[`Agent-Question-Automation.milestones.org`](Agent-Question-Automation.milestones.org) M8.

### Anti-patterns

- Faking the agent's question UI instead of driving the real one — defeats the purpose; the
  whole point is to prove we can drive each real agent.
- Blind keystroke sequences — always re-read the screen model to confirm each input landed.
- Real LLM/provider calls — script via the LLM API Proxy; only the LLM is mocked.

## Cross-References

- [`Scenario-Format.md`](Scenario-Format.md) / [`Scenario-Format.status.md`](../Scenario-Format.status.md) — where `agentQuestion` is added.
- [`Agent-Request-Fixtures.md`](Agent-Request-Fixtures.md) — the tool-definition fixtures that capture and track each agent's question tool, keeping this spec's per-agent mapping honest.
- [`Manager-Agent.md`](Manager-Agent.md), [`Session-Lifecycle.md`](Session-Lifecycle.md) — the Manager-reply behavior and the delivery path under test.
- [`Configuration.md`](Configuration.md) — the `[manager] auto-answer` knob (CLI/env/TOML/REST surfaces, precedence, engine-derived default).
- [`WebUI-PRD.md`](WebUI-PRD.md), [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md) — the inline blocking-question card and inbox-on-stop human fallback.
- [`Notification-Routing.md`](Notification-Routing.md) — the `SessionAwaitingInput` → blocked-bucket / `WebUiInbox` inbox-on-stop path reused for stopped blocking questions.
- [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md) — the metric the integration tests assert.
- [`ah-agent-record.md`](ah-agent-record.md) — the recorder `inject_message` PTY channel used for TUI-driven answers.
- [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md) — per-agent transport policy the answer transport mirrors.
- [`docs/contributors/Designing-Automated-Tests.md`](../../docs/contributors/Designing-Automated-Tests.md) — the testing principles and harness map.
