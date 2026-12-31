---
title: Agent Question Automation & Test Design
status: Draft
last_updated: 2026-12-28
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
   (distinct from an async feedback request), the **Manager's mandate** (its
   `[manager] auto-answer` category set) that governs whether Agent Harbor answers it
   automatically (via the Manager) or asks a human, and the **human fallback** (inline activity-feed card + inbox-on-stop) when a
   category is not auto-answered.

This is a test-design spec in the spirit of
[`tests/unified-e2e/Unified-E2E-Test-Design.md`](../tests/unified-e2e/Unified-E2E-Test-Design.md)
and [`tests/fleet-e2e/Fleet-E2E-Test-Design.md`](../tests/fleet-e2e/Fleet-E2E-Test-Design.md),
and follows the principles in
[`docs/contributors/Designing-Automated-Tests.md`](../docs/contributors/Designing-Automated-Tests.md).

## Status & Known Gaps (read this first)

This initiative's real-agent coverage to date is **honest but partial**, and the partial part is
the mode most users actually run. Two gaps are called out plainly so nobody mistakes the current
state for "question automation works for real agents":

### Gap 1 — real-agent coverage is ACP-only; **native TUI question automation is NOT delivered for any agent**

Every real-agent milestone delivered so far (M2, M3, M8, M10) was built and validated **entirely
over ACP** — the `acp-client-runs-scenario` harness driving `session/request_permission` (and, in
M10, a _scripted_ inbound `request_user_input`). The **native TUI mode** — the normal terminal UI
users run agents in via `ah codex`, `ah claude`, `ah <agent>` — has **no working question
automation for any agent today**. Concretely, as verified in the current tree:

- The per-agent TUI recognizer/driver in
  `crates/ah-scenario-format/src/agent_question/tui.rs` (`recognize`, `drive`, `QuestionDriver`,
  `keystrokes_to_bytes`, `confirm_landed`) are **pure functions with ZERO production callers** —
  exercised only by golden-screen unit tests
  (`crates/ah-scenario-format/tests/agent_question_tui.rs` +
  `crates/ah-scenario-format/tests/golden-screens/`).
- The native-TUI runner `crates/ah-agents/src/pty_running_agent.rs` (`PtyRunningAgent`) does
  **not** emulate a vt100 screen from PTY output, does **not** call `recognize()`, and does **not**
  inject answer keystrokes. Its permission/question handling is an explicit **TODO**:
  `respond_to_permission` returns `NotSupported` ("permission responses require keystroke macros
  (TODO)").
- The native-TUI E2E matrices
  (`tests/e2e-tests/acp-client-runs-scenario/tests/matrix_native_tui.rs`,
  `crates/ah-cli/tests/remote_agent_matrix.rs`) drive real agents and cover prompts / tools /
  events but contain **zero `agentQuestion` scenarios**.
- **Net effect:** when a real agent asks a question in native TUI, Agent Harbor does nothing — the
  session waits for a human at the terminal. This is true for **every** agent.

This is a direct consequence of the M1→M2 history: **M1** scoped the TUI question model as a
golden-fixture **pure-function** model and explicitly noted the golden fixtures were "to be
replaced with byte-for-byte real captures in M2's real-agent matrix." But **M2 pivoted to ACP
`request_permission`**, so the real-agent validation of the native-TUI recognizers **never
happened**, and no milestone since has wired `recognize`/`drive` into a production runner. The
recognizers are plausible but **unproven against real terminal output**, and nothing in production
calls them. Closing this is the core user-facing deliverable, planned in **M12+** (see the
[milestones](../milestones/Agent-Question-Automation.milestones.org)).

### Gap 2 — the capability model is aligned to the wrong agent set

The authoritative supported-agent list is the `AgentSoftware` enum
(`crates/ah-domain-types/src/agent.rs`). The non-cloud CLI agents with a real `ah <agent>` launcher
(`has_direct_launcher`) are:

> **Codex, Claude, Copilot, Gemini, OpenCode, Qwen, Cursor (CLI), Goose, Grok, Amp.**

The AQA `QuestionAgent` / capability model
(`crates/ah-scenario-format/src/agent_question/capabilities.rs`) is currently **out of sync** with
that set:

- It models agents Agent Harbor does **not** support: **Cline**, **Continue**, **Aider** — none
  have an `AgentSoftware` variant or an `ah <agent>` launcher (Cline/Continue are editor
  extensions; Aider is not supported).
- It **omits** supported agents: **Copilot**, **Qwen**, **Cursor**, **Amp**.
- Captured request fixtures exist for only **5** agents
  (`agent-requests/{claude, claude-code, codex, grok, opencode}`); there are **none** for
  gemini, goose, copilot, qwen, cursor, or amp — so most of the capability table is authored
  without a fixture to validate it against.

The native-TUI initiative must target the **actual supported set** and drop/deprecate the
unsupported Cline/Continue/Aider entries from the model. This realignment (and building/validating
a recognizer for every genuinely supported agent) is planned in **M13**. See also the M9/M11
capability model (§"Fixture-Grounded Capability Registry & Validity" and §"The transport dimension
— declared ≠ reachable (M11)") and the M4 park/release machinery (§"Synchronous Blocking Questions
vs. Async Feedback Requests") that M12 reuses.

### Gap 3 — the browser does not get every prompt whole, and cannot approve a safety prompt

Measured 2026-12-03 in [Agent-Prompt-Parity.md](Agent-Prompt-Parity.md), against the operator's
requirement that is [AQA-REQ4](#aqa-req4): of the 16 supported agents' prompts, questions reach
the browser as labels only; three agents' permission dialogs arrive as a bare yes/no; a safety
prompt cannot be answered from the browser at all; plan approvals and login dialogs are
recognized for no agent; and the answer route reports a delivery as accepted before the agent
took it.

### What IS delivered (so the credit is honest too)

The ACP path is genuinely built and tested end-to-end: the first-class blocking-question category
and contract event (M4), the `--auto-answer` knob → `ConsentBoundary` (M5), the WebUI/TUI inline
human-answer cards + inbox-on-stop (M6/M7), the Manager-stream golden-snapshot real-agent E2E over
a held `request_permission` gate (M8), the fixture-grounded no-substitution capability registry
(M9), the scripted genuine-`request_user_input` production pipe (M10, with the real-Codex-over-ACP
leg an externally-blocked tracked skip), and the transport-aware model (M11). All of that is real.
It is just **not** the native-TUI pipe, which remains the gap above.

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
  [`Scenario-Format.status.md`](../docs/archive/milestone-status/Scenario-Format.md); this spec adds only the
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
blocking question as its own taxonomy entry so that the answering policy (the mandate,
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
> [`Agent-Question-Automation.milestones.org`](../milestones/Agent-Question-Automation.milestones.org) M4.

<a id="answering-policy-the---auto-answer-knob"></a>

## Answering Policy: the Mandate's Category Set

Whether Agent Harbor **automatically answers** a blocking question (or an approval gate, or an
async feedback request, or makes a product decision) on the user's behalf — instead of asking a
human — is the Manager's **mandate**: part of the workspace configuration, whatever the
session's operator or its launch setting
([Manager-Agent.md → FM-REQ8](Manager-Agent.md#fm-req8-drafted-and-automatic-answers-on-a-timeline),
_Approved 2026-12-27 by ZK (Manager mandate)._). Its configured policy is the
`[manager] auto-answer` key, a **set** of category values read only from the trusted
configuration layers
([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule);
approval: pending). The set is compiled into the Manager's internal
[`ConsentBoundary`](Manager-Agent.md#the-mandate-and-the-consent-rule)
(`crates/ah-manager-agent/src/decision/boundary.rs`). The Manager answers a particular
question only when the set and its Behavior Files allow it, and asks a person otherwise.

### Category values

Comma-separated, extensible, with two shortcuts:

| Value               | Meaning                                                                                                                                                                                     |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `questions`         | Synchronous `agentQuestion`s the agent asks (free-form / choice).                                                                                                                           |
| `permissions`       | Tool/approval gates — ACP `request_permission`, policy gates, sudo-style approvals.                                                                                                         |
| `feedback`          | Async feedback requests (`CreateFeedbackRequest`).                                                                                                                                          |
| `product-decisions` | The Manager decides an open product question itself rather than waiting.                                                                                                                    |
| `safety-prompts`    | A third-party agent's own destructive-command confirmation (on by default).                                                                                                                 |
| `continue`          | The Manager may urge the session on with a `continue` that decides nothing. Every category above except `safety-prompts` implies it. ☐ Not built: the code does not know this category yet. |
| `all`               | Shorthand for every category above **except** `safety-prompts`.                                                                                                                             |
| `none`              | Shorthand for the empty set: no category, not even `continue`.                                                                                                                              |

`safety-prompts` is the odd one out, deliberately. It does not cover a question Agent Harbor
asks or relays; it covers the confirmation screen a third-party agent raises for itself before a
destructive command — today Claude Code's critical-path `rm` prompt, the one that survives
`--dangerously-skip-permissions`. That prompt exists because the command can wipe a disk, so
answering it removes a check, and Agent Harbor may do so only when it has put its own check in
place. It has: the session writes to its own branch/overlay filesystem and the supervising agent
reviews at the session's end what changed outside the workspace, so an accepted prompt is
reviewable rather than irreversible. The category is therefore **on by default**, and being on is
only _permission_ to accept: acceptance is additionally gated on the session being veto-live and
write-confined. It is still **not** part of `all`, because `all` mirrors the Manager's four own
actions and this is none of them — so how a default-on `safety-prompts` composes with `all`,
`none` and the default below, and how a session that wants the halts back turns it
off, is settled by S6 of
[`milestones/2026-10-17-Agent-Safety-Prompts.milestones.org`](../milestones/2026-10-17-Agent-Safety-Prompts.milestones.org).
The recognizers, the gate, and the logging are specified in
[`Agent-Safety-Prompts.md`](Agent-Safety-Prompts.md#auto-accepting-safety-prompts).

### Mapping onto `ConsentBoundary`

The resolved set is compiled into a `ConsentBoundary` and fed into `DecisionFramework::decide`:

| Category                                                  | `ConsentBoundary` flag    |
| --------------------------------------------------------- | ------------------------- |
| `questions`                                               | `allow_answer_blocking`   |
| `permissions`                                             | `allow_answer_permission` |
| `feedback`                                                | `allow_async_feedback`    |
| `product-decisions`                                       | `allow_product_decision`  |
| `safety-prompts`                                          | _(none — see below)_      |
| `continue`, or any category above except `safety-prompts` | `allow_continue`          |

`all` sets every flag. `none` sets every flag `false`, `allow_continue` included: under a `none`
mandate the Manager takes no act, not even `continue`. A set of `continue` alone sets only
`allow_continue`: the Manager may urge the session on, and it answers no question, approves no
gate, resolves no feedback and makes no product decision.
The evaluation scheduler follows the same rule: under a mandate whose set names no
category of the Manager's boundary (`none`, or `safety-prompts` alone), or a mandate
that cannot be read, the scheduler gives an item no automated Manager action at all,
and it is left to the operator
(_Approved 2026-11-26 by ZK (B34)._
[Manager-Agent.md → The evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler),
"Which boundary").

`questions` and `permissions` are separate flags (operator decision, 2026-11-11). Both are
synchronous, blocking waits released the same way (`Session::deliver`), and both are the
Manager's `answer_blocking_question` action, but answering a permission gate decides whether a
gated operation runs. So answering a **permission gate** needs `permissions` in the set
(`allow_answer_permission`), and `questions` alone never permits it; answering a **question**
needs `questions` (`allow_answer_blocking`), and `permissions` alone does not permit that either.
`DecisionFramework::decide` clamps an answer against the flag of the wait it answers, and the
boundary the Manager's prompt shows is the one for that wait. Which waits are permission gates
is in [Answering a permission gate](#answering-a-permission-gate).

`safety-prompts` maps to **no** `ConsentBoundary` flag. The boundary's four flags mirror the
Manager's four actions, and accepting an agent's own safety confirmation is none of them — it is
not a decision made from a question's text. Code therefore reads the category directly, with
`ah_domain_types::safety_prompts_enabled`, and `consent_boundary_from_categories` ignores it.

<a id="delivering-to-a-held-question"></a>

### Delivering to a held question

A session **held on its question** (a blocking `request_permission` or question RPC
the agent is waiting on) takes whatever is delivered to it as the question's reply:
the release bridge resolves the held RPC with the first message that arrives, and
on an approval gate it selects the allow option. A Manager steer to such a session
would therefore decide the question, and on an approval gate approve the gated
operation, although the session's set allows `continue`.

So a session held on its question receives **only an answer to the question**
(`answer_blocking_question`, and only when the boundary allows it). Every other
action — `continue`, `continue_while_asking_async`, `make_product_decision` — is
refused at the delivery seam (`ManagerDelivery::carry_out` returns
`HeldOnQuestion`), whichever Manager chose it and whenever it was evaluated, and the
question stays open for the operator. The
[evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler) applies the same
rule before it delivers, so it records such an evaluation as deferred. This is the
rule [Inbox-Prioritization.md → Deadline-anchored timing](Inbox-Prioritization.md#deadline-anchored-timing)
states for the deadline evaluation, applied to every Manager delivery.

The answer reaches the held question by the route that parked it:

- **A feedback request** (an SDK or ACP question, parked under the feedback
  request's id) is answered through the feedback table, which releases the held
  RPC.
- **A native TUI question** (parked by the session recorder's question pipe,
  under the agent's own id for it) is answered through that recorder. The server
  sends it `DeliverManagerQuestionAnswer`. The pipe drives the answer into the
  agent's question exactly as it drives a human's `DeliverQuestionAnswer`:
  recognize, drive, confirm. It then resumes the session as `Manager`. A human
  answer marks the session attended; the Manager's does not. The recorder takes
  either frame on its control connection or on its session socket. Nothing is
  typed into the terminal, where it would be taken as the reply.
  Both frames name the request the question is parked under, and the recorder
  drives an answer only while that question is the one parked: an answer for
  another request, or for a question already answered, is refused
  (`question_answer_refused`) and nothing is typed. So an answer that arrives
  after its question was answered never lands on the next question, and a
  repeated frame is never driven twice. Success is reported for the request it
  names.
  When the question is a native tool-approval dialog (a permission gate,
  § Answering a permission gate), the answer is first mapped onto the option it
  chooses by that section's rules. The pipe drives that option's label. An
  answer that chooses none is refused, and the dialog stays open for the
  operator.

A person's answer to a held question takes the same route as the Manager's, with the person as
the deliverer: a feedback request through the feedback table, a native TUI question through the
session's recorder as `DeliverQuestionAnswer`
([AQA-REQ1](#aqa-req1) – [AQA-REQ3](#aqa-req3), ☐ proposed; [AQA-REQ4](#aqa-req4),
approved).

<a id="answering-a-permission-gate"></a>

### Answering a permission gate

Operator decision, 2026-11-11.

**What is a permission gate.** An approval the agent waits on before it runs an operation: an
ACP `session/request_permission`, and any other wait the server cannot tell apart from one.

- A gate reaches the timeline as an `agentQuestion` whose options each carry the ACP
  `PermissionOptionKind` they were offered as (`permission`: `allow_once`, `allow_always`,
  `reject_once` or `reject_always`). An `agentQuestion` with such options is a permission gate,
  and the inbox lists it as `permission_gate`.
- A wait known only as a pending question (`SessionAwaitingInputKind::QuestionPending` with no
  `agentQuestion` saying what it asks) may be a gate, so the Manager treats it as one: answering
  it needs `permissions`.
- A native agent's tool-approval dialog that the recorder's screen recognizers turn into an
  `agentQuestion` (OpenCode's "Allow once / Allow always / Reject", Cursor's "Run (once)", and the
  like) is a gate too, and its options carry their permission kinds as an ACP gate's do. ✓ Built
  (2026-11-24). Each recognition says whether it read a gate (`RecognizedQuestion::gate`). The
  approval-dialog recognizers of Amp, Copilot, Cursor, OpenCode, Goose and the Antigravity CLI
  read only gates. So does Claude Code's tool-permission dialog recognizer ("Do you want to
  …?" over `1. Yes` … `N. No, …`). It runs before the `AskUserQuestion` one, which would
  otherwise read the dialog as a question. A gate's options are marked from their labels:
  - `Reject`, `Skip` and `No` refuse;
  - `Always`, `All`, "don't ask again", or an allowlist or auto-run grant allows from now on;
  - `Allow`, `Run` and `Yes` allow once.

  A bare yes/no dialog gets the options `Yes` (allow once) and `No` (reject once)
  (`ah_agents::native_tui_question::recognized_to_contract`). Marking them is what lets the
  Manager deliver to native-TUI questions without answering a dialog under `questions` alone
  (§ Delivering to a held question).

**How an answer releases it.** The Manager's answer to a gate is text, and a gate takes an
option. The release maps one onto the other, and never approves what it cannot read as an
approval:

1. An answer that names an offered option, by its id or its label (case and surrounding
   whitespace ignored), selects that option.
2. Otherwise an answer whose first word is a refusal (`no`, `deny`, `reject`, `don't`,
   `do not`, `never`, `stop`, `cancel`) **denies the gate**: it selects the `reject_once` option,
   else another reject option, and cancels the request when none is offered.
3. Otherwise an answer whose first word is an approval (`yes`, `allow`, `approve`, `proceed`,
   `ok`, `okay`, `go`, `sure`, `confirm`) approves it once: it selects the `allow_once` option.
   An approval never selects `allow_always`, which grants more than this gate, unless the answer
   names it (rule 1), so at a gate that offers no `allow_once` it falls to rule 4.
4. Any other answer releases nothing. The delivery fails, the gate stays open for the operator,
   and the scheduler retries the evaluation later as one that did not decide.

The answer mapped is what the answerer wrote: a Manager answer arrives framed for the agent
(`[from: Manager]`, perhaps after the multi-participant preamble), and the framing is removed
before the mapping, while an untrusted sender's envelope is never read as an answer. The same
mapping applies to the operator's answer delivered as text, so a "No" typed into the inline card
denies the gate too.

### Layers: trusted configuration only

_approval: pending._ The set is the TOML key `[manager] auto-answer = ["questions", "permissions"]`,
read only from the layers whose `Scope::trust_tier` is `configured`: the system and user files
(never the managed file, whose tier is the invoking user's), the database org, team, workspace
and repository layers, and the workspace file at its enrolled revision
([Configuration.md → Security-critical keys and the monotonic policy floor](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).
A value in a repository's `.agents/config.toml` or `.agents/config.user.toml`, or in the
workspace file at another revision, is ignored and reported by `ah config --explain-security`;
so is a launch's: `--auto-answer`, `AH_AUTO_ANSWER` and `--config` do not change the
Manager's categories, and the launch prints a warning naming the key when they set one. The
REST `manager.autoAnswer` field of `CreateTaskRequest` and `POST /api/v1/sessions` is accepted
and its Manager categories are ignored. The trusted-only rule applies to the key's Manager
categories. `safety-prompts` is not a Manager category: its element of the key keeps S6's
layers, and its surfaces and its default are S6's
([`Agent-Safety-Prompts.md`](Agent-Safety-Prompts.md#auto-accepting-safety-prompts)).

Every category value, `safety-prompts` included, is parsed by the one `AutoAnswerCategory` enum,
so no layer spells one differently or drops it silently. An invalid value in any layer is an
error naming that layer.

### Default

☐ Open point (approval: pending): the decision of 2026-12-27 does not settle what the set is
when no `configured` layer sets it. Until it is settled the unset key is **`none`**, applied
after the layers merge, as a session with no stored set was before: the Manager decides nothing
on its own
([Manager-Agent.md → The mandate and the consent rule](Manager-Agent.md#the-mandate-and-the-consent-rule)).
The engine a session runs under, and the command that launched it, do not change the default.
Whether the Manager answers a question in the set is its judgement under the Behavior Files;
`ah-lib/roles/default-autonomy.md` applies when the workspace has none.

**Where the mandate is consulted.** Only where an agent can raise a blocking question. Any run
with a Manager available consults it on demand: when a question arises, the Manager's
[`DecisionContext`](Manager-Agent.md) is assembled at that moment (from the task, the raised
question, and the requirements) and the boundary is applied to that single
decision. The rigid generation phases (`ah spec new`, `ah research new`, `ah plan new`) are
single-turn and cannot pause to ask, so no decision arises there.

### Interaction with the autonomy curve

The mandate's set is the **hard capability gate** — it decides _whether_ a category may be
auto-answered at all. The [`AutonomyCurve`](Manager-Agent.md#autonomy-bias)
(`crates/ah-manager-agent/src/decision/autonomy.rs`) remains the orthogonal **timing
refinement**: even when a category is enabled, the curve may still **defer early** (answer only
after a configured elapsed time). A category **not** in the mandate is never auto-answered
regardless of the curve. The two compose: the mandate opens the door; the curve decides
_when_ to walk through it. ☐ A proposed timing mode also evaluates the decision shortly before
the session's prompt cache expires
([Inbox Prioritization → Cost-Aware Auto-Answer Timing](Inbox-Prioritization.md#cost-aware-auto-answer-timing)).

### Question automation mode: who answers

The mandate's set decides **whether** a category may be answered without a human.
`question_automation.mode` decides **who** answers when it may. It is a workspace
configuration key (`ah workspace init --template zero-human-*` writes it), part of the
mandate and so read from the `configured` layers only; the per-task REST field
(`manager.questionAutomation`) is ignored, as a launch does not change the mandate
(approval: pending). It has two values:

| Value              | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `manager`          | The default. The Manager Agent answers when the mandate allows `questions`; otherwise the question waits in the human Inbox.                                                                                                                                                                                                                                                                                                       |
| `oracle-consensus` | The zero-human mode. Forks of the Manager session, each seeded with its unified context ([FM-REQ22](Manager-Agent.md#fm-req22-unified-three-part-manager-context-workspace-index-manager-behavior-files-manager-journal)), answer from existing textual artifacts on at least `min_review_vendors` independent model families, and they must agree. The human Inbox is not used unless `question_automation.no_quorum` is `human`. |

☐ Proposed (2026-11-30; not built:
[record](../issues/2026-11-30-oracle-consensus-answers-through-a-coordinator-oracle-fm-areq22-replaced-and-a-single-manager-answers-under-its-label.org)).
When fewer than `min_review_vendors` model families can be reached, or their answers do
not agree, the question is handled as `question_automation.no_quorum` says. It is a
workspace configuration key beside `question_automation.mode` and a per-task REST field
(`manager.questionAutomationNoQuorum`), and it has three values:

| Value   | Meaning                                                                                                                                                                                                                                                                                                                                                                                                         |
| ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `retry` | The default. The question is held: the session waits `blocked` with the reason `oracle_quorum_unavailable` or `oracle_disagreement`, and the forks try again periodically. The human Inbox is not used.                                                                                                                                                                                                         |
| `alert` | As `retry`, and the operator is also notified ([Notification Routing](Notification-Routing.md)) that a zero-human question is held.                                                                                                                                                                                                                                                                             |
| `human` | The forks race the operator. The question enters the human Inbox while the forks keep trying. If they reach a quorum before the operator has seen the item (a [viewing heartbeat](REST-Service/API.md#viewing-heartbeat) for its session received after it entered the Inbox), they answer it and the item is withdrawn from the Inbox. Once the operator has seen it, the forks stop and the operator answers. |

`oracle-consensus` compiles `questions` into the mandate's set
(`QuestionAutomationMode::apply_to`), so a configured `none` is replaced by `questions`
and every other named category is kept.
Both keys come from the same `configured` layers, so no launch and no REST client can route a
question to the human Inbox in a zero-human workspace. `ah-cli` exposes the routing decision as
`route_blocking_question` (human Inbox, Manager, or oracle consensus). Because replacing a
configured choice must not be silent, `ah config --explain` reports the override when the
configured set did not cover `questions` (approval: pending).

### The answering timeline

☐ Proposed (2026-10-21). Every item that waits for the operator — a blocking
question, a permission gate, an ended turn, an async feedback request — follows one
timeline, measured from the moment it entered the inbox:

| Time                    | What happens                                                                                                                               | Gated by                                                  |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------- |
| 0                       | The item enters the [inbox](Inbox-Prioritization.md) and the operator is notified through [Notification Routing](Notification-Routing.md). | —                                                         |
| `time-to-prepare-draft` | A manager prepares a **draft answer**, shown on the item with a one-click **Send draft** (editable before sending).                        | the item's category in `auto-draft`                       |
| `time-to-answer`        | The manager **answers** on the operator's behalf, following its draft when it has one.                                                     | the item's category in the mandate, and the autonomy bias |

- **Drafting without answering is a supported configuration**, and the expected one
  for an operator who wants every decision to pass through their hands but not to
  write every answer: `auto-draft = ["all"]`, `auto-answer = ["none"]`.
- **The operator's answer ends the timeline.** Sending the draft, editing it, or
  answering directly cancels every later step. A draft that arrives after the
  operator answered is discarded. A Manager composing an answer when the
  operator sends theirs never delays or refuses it: the operator's send wins,
  ends the Manager's claim and cancels its evaluation, and the inbox shows
  the Manager composing with a button to stop it (_Approved 2026-11-26 by ZK (B35)._
  [Manager-Agent.md → The user's send wins](Manager-Agent.md#the-users-send-wins)).
- **An item on the operator's screen is not answered for them.** While the operator
  has the item open (its task-details page shows it), the `time-to-answer` timer is
  held; it resumes, with the time already elapsed, when they navigate away. Drafting
  is not held: a draft appearing while they read is help, not a race.
- **Who drafts** is the Manager's event fork
  ([Manager-Agent.md → FM-REQ25](Manager-Agent.md#fm-req25-events-are-processed-by-short-lived-event-forks-seeded-from-the-journal-how-long-a-fork-lives-is-a-knob---loop-smart)),
  which takes the campaign's context from the journal and the specs; it may also reframe
  the question or pass it on (FM-REQ55). See
  [Manager-Agent-Invocations.md → Draft answer](Manager-Agent-Invocations.md#-draft-answer).
  The operator removed the `manager.drafter` choice between a campaign-manager fork and a
  fresh agent (approved 2026-11-27 by ZK (ah-manager-questions q2)).
- **The answer step is the existing decision.** At `time-to-answer` the Manager runs
  [Answer implementer question](Manager-Agent-Invocations.md#answer-implementer-question)
  with the draft injected as its recommendation; the mandate remains the hard
  gate, and a category outside it is never answered, whatever the timer says. A
  `continue` is allowed only when the mandate's set covers it (`continue`, or any
  category that implies it); under `none` not even a `continue` is
  ([Mapping onto `ConsentBoundary`](#mapping-onto-consentboundary); approval: pending,
  correcting "The `continue` action stays always allowed").
- **`auto` answers what the specs settle at once.** With `time-to-answer = auto`, a
  draft whose confidence is `settled-by-spec`
  ([Draft answer](Manager-Agent-Invocations.md#-draft-answer)), in a category `auto-answer` permits, is
  sent as soon as it is prepared; every other draft waits as for `10m`.
  `ConsentBoundary` stays the hard floor: `auto` shortens the wait, never what may be
  answered. ☐ Not implemented: FM6 of
  [the Fleet and Campaign Manager plan](../milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org).
- **Timing modes compose.** `time-to-answer` is the `elapsed` arm of
  `--auto-answer-timing`. Under `cache-deadline` the answer fires at the cache
  deadline minus the fire margin instead, when that deadline applies; under
  `earliest`, at whichever of the two comes first
  ([Inbox Prioritization → Deadline-anchored timing](Inbox-Prioritization.md#deadline-anchored-timing)).
  An explicitly configured autonomy curve overrides `time-to-answer` for the
  categories it covers.
- **Defaults.** `auto-draft` keeps its engine-derived default: under the
  `agent-harbor` and `manager-harness` engines it defaults to `all`; under `native`, to
  `none` (approval: pending; drafting grants nothing). `time-to-prepare-draft` defaults to 1 minute and
  `time-to-answer` to 10 minutes.

| Key                             | CLI / env                                                         | Type                           | Default        |
| ------------------------------- | ----------------------------------------------------------------- | ------------------------------ | -------------- |
| `manager.auto-draft`            | `--auto-draft <comma-set>` / `AH_AUTO_DRAFT`                      | category set, as `auto-answer` | engine-derived |
| `manager.time-to-prepare-draft` | `--time-to-prepare-draft <DURATION>` / `AH_TIME_TO_PREPARE_DRAFT` | duration or `off`              | `1m`           |
| `manager.time-to-answer`        | `--time-to-answer <DURATION>` / `AH_TIME_TO_ANSWER`               | duration, `off`, or `auto`     | `10m`          |
| `manager.notification-hold`     | `--notification-hold <DURATION>` / `AH_NOTIFICATION_HOLD`         | duration                       | `15m`          |

All four are precedence-participating, with defaults applied after the layers merge,
and are carried per task on `CreateTaskRequest` in the `manager` block
(`{ "manager": { "autoDraft": [...], "timeToPrepareDraft": "1m", "timeToAnswer": "10m",
"notificationHold": "15m" } }`).

Before the Manager presents an item to the operator (a draft, a reframe or a pass-on),
it enhances the question: it makes it well-formed and attaches a decision bundle; it
does not when it answers the item itself
([Manager-Agent.md → Enhancing a question before it is presented](Manager-Agent.md#enhancing-a-question-before-it-is-presented)).
`auto-draft` is therefore the mode in which the operator gets every question enhanced
with a proposed answer, and there is no separate setting for it. For an item whose
category is in `auto-draft` or `auto-answer`, the notification at time 0 in the table
above is held while the Manager prepares what it will present, for at most
`manager.notification-hold` at `normal` effective priority; the holds of the other
levels scale from it, and an `urgent` item is notified at once. The timeline's times
still count from entry. _Approved 2026-12-17 by ZK (manager ask and the Secretary)_: the
urgency-scaled hold. What ends the hold and the key's name: _Approved 2026-12-18 by ZK (manager ask and the Secretary)._ When the Manager enhances:
_Approved 2026-12-20 by ZK (q-20261220T221920-51d647)._

`manager.auto-answer-timing` (Inbox Prioritization M6) chooses
when the decision is evaluated, as the bullet above describes. It is resolved
like the keys in the table: `--auto-answer-timing <elapsed|cache-deadline|earliest>`,
then `AH_AUTO_ANSWER_TIMING`, then the repo-user, repo, user and system
`[manager] auto-answer-timing`, with `elapsed` applied after the layers merge. An
invalid value is an error naming its layer. It is carried per task as
`{ "manager": { "autoAnswerTiming": "cache-deadline" } }`. The schedule, the fire
margin and what the Manager may do at the deadline are specified in
[Inbox Prioritization → Deadline-anchored timing](Inbox-Prioritization.md#deadline-anchored-timing).
The setting is resolved, validated and carried to the task executor, and stored
with the session. The REST server's
[evaluation scheduler](Manager-Agent.md#the-evaluation-scheduler) fires evaluations
at the scheduled time. It starts only on a server given a Manager LLM, and no
production configuration gives one yet, so in a shipped daemon or hub the setting
still does not change when a running session is answered
([issue](../issues/2026-11-05-manager-has-no-evaluation-scheduler.org)).

### Interaction with adopted Design Principles and batch pacing

While `--auto-answer` and the consent boundary gate _permission_ (never
permitting autonomous resolution of security or sandbox loosening, credentials
including any `PENDING` credential-minting clause, spending or billing, public
publication, or requirement/principle approval) and `AutonomyCurve` shapes
_timing_ for open-ended judgment calls, adopting approved product and shared
[`Design-Principles.md`](Design-Principles.md) widens the class of in-boundary
technical questions the Manager can answer immediately with high-confidence
alignment, informed by online state-of-the-art research (which informs
trade-offs without acting as standalone authority, using generic technical
search queries that carry no workspace code, internal names, paths, or private
content;
[Manager-Agent.md → Adopting Design Principles to Increase Aligned Autonomy](Manager-Agent.md#adopting-design-principles-to-increase-aligned-autonomy)).
When settling multiple queued questions after a principle is adopted, delivery
is paced per target session so each active session has time to react to an
arriving answer notification before receiving another.

## Human Fallback: Inline Card + Inbox-on-Stop

When a blocking question's category is **not** in the mandate (so Agent Harbor will not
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
  Until then the session view (on a hub too) shows the session as waiting as well
  (`awaiting_input: true`, state `waiting_on_operator`), even after its agent process has
  exited: [Session-Activity-States.md § A question outlives its agent](Session-Activity-States.md#a-question-outlives-its-agent)
  (operator decision, 2026-11-10).

☐ When a draft exists ([The answering timeline](Manager-Agent.md#the-answering-timeline)), the card
shows it pre-selected or pre-filled, marked as the manager's draft with its
rationale and confidence, and a **Send draft** button beside **Submit**.

☐ A question the Manager reframed reaches the human as the Manager's reframed question,
which takes the original's place in the inbox, and a question it passed on reaches them
as the agent's own, with the Manager's note and its proposal when it wrote them
([Manager-Agent.md → FM-REQ55](Manager-Agent.md#fm-req55-the-manager-answers-reframes-or-passes-on-a-sub-agents-question-as-the-answering-modes-allow);
approved 2026-11-27 by ZK (ah-manager-questions q2); not built).

This is the human half of the same mechanism the Manager uses when a category **is** in
the mandate: the answer transport (`Session::deliver`) and the originating request's
lifecycle (reaching `Answered`) are identical; only the **answerer** (human vs. Manager)
differs.

<a id="aqa-req1"></a>

### AQA-REQ1: A person's answer to a native TUI question is delivered to the session's recorder

☐ Proposed (2026-11-24). Operator requirement (2026-11-24), verbatim: "You should build the
gaps that were identified."

The gap: the inline card's answer never reaches a native third-party TUI agent. Observed
(2026-11-24, from the code): the WebUI's `ApiClient.answerQuestion`
(`js-libs/rest-client/src/client.ts`) posts `{ "response": <answer> }` to
`POST /api/v1/sessions/{id}/feedback/{requestId}/respond`, a route `ah-rest-server` does not
register (`server.rs` has only the task-scoped `/tasks/:id/feedback/:fid/respond`, and no
`/sessions/:id/feedback/*` route at all, so the card's answer is a `404` for every session, ACP
ones included). The recorder side exists: `TaskManagerMessage::DeliverQuestionAnswer`
(`crates/ah-core/src/task_manager_wire.rs`) reaches `RecorderQuestionPipe::deliver_answer`
(`crates/ah-tui/src/native_tui_question_pipe.rs`), which drives the answer and resumes the
session as `Human`; only tests send it
(`tests/e2e-tests/acp-client-runs-scenario/src/native_tui_harness.rs`). The question the pipe
parks is held under the recorder's own id `<session>:native-question:<n>` (the
`SessionAwaitingInput` / `AgentQuestion` `request`), which is not a feedback id: the feedback
handlers parse ids as `i64` (`handlers/feedback.rs` `parse_feedback_id`) and refuse it. The
Manager's path to the same question is the separate frame `DeliverManagerQuestionAnswer`
(§ Delivering to a held question; [issue](../issues/2026-11-24-the-managers-answer-to-a-native-tui-sessions-held-question-is-refused-as-a-bad-feedback-id.org)).

Stated as an outcome: a person who answers a held native TUI question from the WebUI card or
the inbox has that answer driven into the agent's question, or is told why it was not.

- **The route.** `POST /api/v1/sessions/{sessionId}/feedback/{requestId}/respond` exists
  ([REST-Service/API.md § Answer a held question](REST-Service/API.md#answer-a-held-question)).
  Its body is the card's: `{ "response": AgentQuestionAnswer }` with exactly one of
  `{ "text" }`, `{ "optionIds": [...] }`, `{ "confirm" }`.
- **Routing on the hold.** The server reads the session's open question: the latest
  `agent_question` whose `request` is `{requestId}` and that no `session_resumed` (or answer)
  has closed since.
  - A `{requestId}` that is a feedback id (an SDK/ACP question parked under a feedback
    request) is answered exactly as the task-scoped respond route answers it, on the session's
    task.
  - Any other `{requestId}` (a recorder-parked native question) is delivered to the session's
    recorder as `DeliverQuestionAnswer { request, answer }`, bound to the question as
    § Delivering to a held question says, through a new
    `TaskController::deliver_question_answer` beside 9e9d7b0ff1's
    `deliver_manager_question_answer`, over the recorder's control connection or its session
    socket, whichever the executor reaches. The answer bytes are the text the pipe matches
    against the dialog's options: `text` as given; each of `optionIds` mapped to its option's
    `label` from the `agent_question` (several labels newline-separated, in the order given); for
    a permission gate, `confirm` and the chosen option mapped by
    § Answering a permission gate (`gate_option_for`). An answer naming an id the question did
    not offer is refused before anything is sent.
- **What the recorder does** is unchanged: the pipe drives the keystrokes, confirms them on the
  re-read screen, emits `SessionResumed { deliverer: Human }`, and marks the session attended
  ([Halt-Discovery.md HD-REQ2](Halt-Discovery.md#hd-req2-a-session-that-stops-making-llm-requests-is-noticed-whatever-the-cause)).
  Nothing is typed into the terminal by the server.
- **Acknowledgement.** The route answers once the recorder has reported for `{requestId}`:
  success when its `SessionResumed { Human }` names the request; refusal when the recorder
  reports it. Today `deliver_answer` returns `false` and says nothing, so the recorder
  reports a refusal as a new session event `question_answer_refused { request, reason, message,
deliverer }` (appended last to `SessionEvent`, so it is also in the session's history), sent
  when nothing is parked, when injecting the answer fails (the option is no longer visible), and
  when the answer is not confirmed before the pipe's confirm deadline (`CONFIRM_TIMEOUT`, 3 s;
  the question is re-parked). The server waits at most 15 s for either; then it answers
  `recorder_timeout` and the question stays open.

Built (2026-11-24, branch `ux-gaps`): the route, the routing on the hold, the answer-to-label
mapping and the `DeliverQuestionAnswer` frame
(`crates/ah-rest-server/src/handlers/session_question_answer.rs`,
`TaskController::deliver_question_answer`, `TaskExecutor::deliver_question_answer`). The
executor sends the frame as it sends the Manager's `DeliverManagerQuestionAnswer`: on the
recorder's control connection, else its session socket. ☐ Not built: the frame's request binding, the acknowledgement on `SessionResumed` and the
`question_answer_refused` event; the route answers `accepted: true` once the recorder's socket
took the frame, and `no_recorder` when it could not be reached.

Observed by: `native_question_takes_the_persons_answer_over_rest` in
`crates/ah-rest-server/tests` (a session parked by an `agent_question` whose request is
`<session>:native-question:1`; the route sends `DeliverQuestionAnswer` with the chosen option's
label to the test controller, which replies with `SessionResumed { Human }`; the response is
`accepted: true`), and a native-TUI e2e in `tests/e2e-tests/acp-client-runs-scenario` (a real
Claude Code leaf's `AskUserQuestion`, answered through the route, continues with the chosen
option, and the session is attended).

<a id="aqa-req2"></a>

### AQA-REQ2: The answer route says whether the answer was taken, with a reason code

☐ Proposed (2026-11-24). Operator requirement (2026-11-24), verbatim: "You should build the
gaps that were identified."

Stated as an outcome: one contract for every answer that reaches an existing session and
question. A refusal to deliver is a `200 OK` whose body says `accepted: false`; it is never
reported as a success, and never only as a transport error the client must interpret.

- **Accepted:** `200 { "accepted": true, "request": "<requestId>", "deliverer": "human",
"status": "answered" | "pending", ... }`. `answered` when the recorder reported the resume (or
  the feedback path committed `answered`); `pending` when a feedback-path answer was durably
  queued (the task-scoped route's `pending`, with its `delivery_operation_id` and
  `delivery_operation_state`).
- **Refused:** `200 { "accepted": false, "reason": "<code>", "message": "<one sentence for a
person>", "request": "<requestId>" }`. Reason codes:

  | `reason`                | When                                                                                                                                                                                                                                                              |
  | ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `question_not_held`     | `{requestId}` is not the session's open question: already answered (by the Manager, from the terminal, or before), withdrawn, unknown.                                                                                                                            |
  | `session_closed`        | The session has ended (completed, failed, cancelled) and its question can no longer be answered.                                                                                                                                                                  |
  | `no_recorder`           | A native question, but the session has no live recorder connection, or its recorder runs no question pipe.                                                                                                                                                        |
  | `answer_not_recognized` | The answer chooses none of the question's options (an unknown option id, a gate answer that maps to no option), or the option is no longer on screen.                                                                                                             |
  | `needs_a_human_choice`  | A `confirm` answer to a permission gate that offers no option it may choose: an approval chooses only `allow_once` (never `allow_always`, rule 3), a refusal `reject_once` or `reject_always`. Nothing is typed and the gate stays held until an option is named. |
  | `answer_not_confirmed`  | The keystrokes were driven but the screen did not show the answer before the confirm deadline; the question is open again.                                                                                                                                        |
  | `recorder_timeout`      | The recorder reported neither a resume nor a refusal within 15 s.                                                                                                                                                                                                 |
  | `session_unreachable`   | A feedback-path answer that the task-scoped route reports as a transport failure (no reachable transport, refused frame, `uncertain`).                                                                                                                            |

  The feedback path maps the task-scoped route's refusals onto these: its `409 Conflict` is
  `question_not_held`, its `400` for an answer it rejects is `answer_not_recognized`, its
  transport failures are `session_unreachable`. An exact replay of an answer already accepted is
  `accepted: true` with the committed state, delivering nothing twice.

- **Still non-2xx** (problem responses): `400` for a malformed body, `401`/`403`, `404` for an
  unknown session.
- **Field names** are exactly `accepted`, `reason`, `message` (and `request`, `deliverer`,
  `status`). `reason` is a stable machine code from the table; `message` is for display and may
  change.

Observed by: `answer_route_reports_each_refusal_reason` in `crates/ah-rest-server/tests` (one
case per row: the response is `200` with `accepted: false` and that `reason`, a non-empty
`message`, and the question still open where the row says so), plus `answer_route_replay_is_not_a_conflict`.

<a id="aqa-req3"></a>

### AQA-REQ3: The WebUI shows a refused answer as a failure, with the server's message

☐ Proposed (2026-11-24). Operator requirement (2026-11-24), verbatim: "You should build the
gaps that were identified."

Stated as an outcome: a person whose answer was not taken sees that it was not, and why, on
the card they answered, and can answer again.

- The rest-client treats a body with `accepted === false` as a failure: `answerQuestion` (and
  the task-scoped `respondToFeedback`) throw `AnswerNotAcceptedError`
  (`js-libs/rest-client/src/errors.ts` `assertDeliveryAccepted`) carrying `reason` (falling back
  to `stopReason`) and `message` (falling back to `detail`, then to a sentence naming the reason).
- The card keeps the question open, keeps what the person entered, and shows the error's
  `message` beside **Submit**; it never shows the question as answered. The same holds for a
  feedback request's row in the question strip of the task page and of a Manager conversation
  (FB-6: "Not sent: <message>" with **Retry**). ☐ Not built: a `question_not_held` or
  `session_closed` refusal should also close the card's input, since answering again cannot
  help; today the card stays answerable for every reason.
- A `200` without `accepted`, or with `accepted: true`, is a success, as before.

Built in the WebUI (2026-11-24, branch `ux-gaps`); the server half is AQA-REQ1 and AQA-REQ2.
Observed by: `js-libs/rest-client/tests/answer-not-accepted.test.ts` (a `200 { accepted: false,
reason: "no_recorder", message: "…" }` rejects with that reason and message; one with only
`stopReason` rejects with it; `accepted: true` resolves),
`webui/app/src/test/__tests__/agent-question-not-accepted.test.tsx` (the card over the real
rest-client shows the server's message and stays answerable), and
`webui/app/src/pages/home/__tests__/home-gaps.test.tsx` (the strip row shows the reason and
keeps the question).

<a id="aqa-req4"></a>

### AQA-REQ4: Every prompt a terminal agent shows reaches the browser whole, and any of its options can be submitted from there

_Approved 2026-12-06 by ZK (AQA-REQ4 and the held prompt)._

Operator requirement (2026-12-03), verbatim: "The browser should be
able to recreate any prompt or dialog displayed by the terminal agent and we should be able to
reliably submit the choice made in the browser. THis needs to be true for all third-party agent
harnesses"

Stated as an outcome: a person at the browser sees each prompt or dialog a supported agent shows
in its terminal as the agent shows it, and can give any answer the terminal would take, with the
same effect. The supported agents are the `AgentSoftware` variants with a direct launcher; the
prompts are its questions, permission (tool-approval) dialogs, safety prompts, plan approvals,
and login and other dialogs. Where each agent stands is measured in
[Agent-Prompt-Parity.md](Agent-Prompt-Parity.md).

- **Whole.** The prompt reaches the browser as one `agent_question` event
  ([REST-Service/API.md § The held prompt](REST-Service/API.md#the-held-prompt)) with its full
  content: the agent's heading, its text, the command it guards, the danger a safety prompt
  names, the step of a questionnaire, and every option the agent offers, in the agent's order and
  wording, with each option's description, preview, key, and whether it takes typed text. One
  shape carries every kind and every agent; there are no per-agent variants.
- **Any option.** The browser can submit any of those options, the approving ones included: a
  permission gate's "allow always", and a safety prompt's "Yes". Each option has a stable id
  (the agent's own, else `opt-<n>` in the agent's order), and an answer names it
  (`{ "optionIds": ["opt-1"] }`, with `text` for an option that takes typed text). A person's
  approval of a safety prompt is that person's decision: it is delivered as the person chose,
  and it does not go through the safety-prompt gate, which decides only when Agent Harbor
  answers by itself ([Agent-Safety-Prompts.md § Auto-accepting safety prompts](Agent-Safety-Prompts.md#auto-accepting-safety-prompts)).
  The exec-time veto still judges the command when it runs
  ([Agent-Safety-Prompts.md § Exec-time veto](Agent-Safety-Prompts.md#exec-time-veto)), and the
  approval is logged with the command and the person, as the gate's acceptances are.
- **Taken or refused.** Each submission is confirmed as taken, or refused with a reason
  ([AQA-REQ2](#aqa-req2)): taken once the agent's screen showed the answer land, refused when
  it did not, never "accepted" because a frame was written.
- **The terminal first.** An answer given at the terminal first closes the browser's copy: the
  card stops taking answers, and an answer sent after it is refused as `question_not_held`.
- **Never a false success.** A failed delivery is never shown as success: the card says "sent"
  until the agent's confirmation arrives and "answered" only then, and shows a refusal's message
  (AQA-REQ3).
- **A step that only confirms the browser's answer** (Claude Code's "Review your answers",
  ZCode's "Review answers") is submitted with that answer, not shown as a second prompt.

**The browser's card.** One card draws every kind from that shape: `AgentQuestionCard`, the
inline question card (WebUI-Task-Details-Page.md, the activity feed). It shows the heading and
step, the danger line of a safety prompt, the agent's text, and the guarded command drawn as
every command is (`CommandLine`). A question keeps its radio or checkbox list, with descriptions
and the preview of the chosen option, and a text field for an option that takes typed text. A
guarded prompt (a permission gate, a safety prompt, a confirmation that carries the agent's
options) offers the agent's own options as buttons, one action each, never a generic Approve /
Reject.

**A safety prompt's approving option takes a deliberate action.** Choosing it does not answer.
It opens a confirmation in the card that shows the exact command again, with **Keep it stopped**
and **⟨label⟩, run it**. Focus moves to **Keep it stopped**, and focus never lands on an approving
button by itself, so Enter cannot approve. The refusing option answers in one action. The
confirmation uses the danger colours without a side stripe (no left-border highlight), the
`focus-ring` utility, and transitions at `duration-base`, which follow `ui.motion`.

Observed by: per supported agent, a native-TUI E2E in
`tests/e2e-tests/acp-client-runs-scenario` (milestone [M14](../milestones/Agent-Question-Automation.milestones.org))
that drives the real agent to each prompt kind it has, checks the `agent_question` against the
capture (every option, in order and wording), answers it over
`POST /api/v1/sessions/{id}/feedback/{request}/respond` once with an approving option and once
with a refusing one, and sees the response say `accepted: true` only after the agent took the
answer; plus an answer given at the terminal first, after which the route answers
`question_not_held`. In the WebUI:
`webui/app/src/components/task-details/cards/__tests__/AgentPromptCard.test.tsx` and
`webui/app/src/stand-ins/__tests__/agent-prompts.test.ts`.

<a id="data-consent-dialogs"></a>

## Data-Consent Dialogs

An agent's first-run dialog can ask for data-sharing consent with the choice already set to
"yes". agy (Google Antigravity CLI) does: a session whose profile has empty onboarding state
opens on "Terms of Service & Data Use" with a checkbox, `[ ] Yes, I agree to help improve
Antigravity CLI`, which may be drawn already ticked, and Enter there toggles or confirms it. The
choice is the operator's alone.

While a data-consent dialog is on the agent's screen:

- **The terminal recorder holds its own input back when it finds the dialog**, in a recording
  that has the native-TUI question pipe. That covers the notification injection's notices, delivered
  prompts and launch prompt, with their submit key
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md)); the overload resume prompt
  ([Halt-Discovery.md HD-REQ6](Halt-Discovery.md)); the `--initial-input` replay; and the
  question pipe's answers, auto-answer and the Manager's alike. A notice waits for
  the next prompt boundary, and a delivered prompt waits for one as long as it does for any
  question. Before the recorder writes a held or replayed frame, pastes a notice or a prompt, or
  presses a submit key, it looks at the screen with the output the agent has already sent taken
  in. The question pipe reads its own screen.
- **Held input goes out in order, once the dialog is gone.** The recorder looks on each of its
  ticks, every 500 ms while it holds something. A frame goes out at the second of two looks in a
  row that find no dialog, no question, approval or safety prompt, and no blank screen (the pause
  between two pages), when one of these also holds at both: the agent has written nothing since
  before the first look and had been quiet for 150 ms then, or its composer is read, empty for a
  text, empty or holding the text for the submit key after it. So an agent that never stops
  drawing gets its input when its composer can be read. Two frames are at least the submit delay
  (`--initial-input-submit-delay-ms`) apart, so an agent does not read the submit key as a pasted
  line break. Text waits while the composer shows a draft of the operator's. A held overload
  resume prompt is dropped when its episode closes.
- **A submit key is withheld when the dialog came up after the paste.** A notice is given back to
  the queue, and a delivered prompt or launch prompt is answered as ambiguous. When the dialog
  comes up before the submit is confirmed, the submit key is not pressed again and the prompt is
  answered as unconfirmed. An agent's safety prompt
  ([Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)) that comes up after the paste gets no
  submit key either, and no frame of the recorder's own. Nothing more is pasted until the
  composer reads empty or the agent starts a turn, so the text is not there twice. On a safety
  prompt, on a screen that is blank after a dialog, or while the dialog is being replaced, the
  key waits for a later look, for two seconds at most, and is then withheld. A blank screen
  counts so only until the agent has shown its composer or started a turn.
- **The operator is told what was not sent.** The keys they typed while a paste and its
  confirmation were pending (a few seconds at most) were meant for the composer, and an Enter
  among them would confirm the dialog: they are not sent, except Ctrl+C, which confirms nothing
  and goes through. The status row says that input was not sent, without quoting it, that a pasted
  message may still be in the agent's input, and that the launch prompt was not submitted. These
  notices stay while the operator answers the dialog, until the agent starts a turn; the first and
  the last also end when the operator submits text of their own.
- **The dialog waits for the operator.** The question pipe parks it as Input-Required
  (`SessionAwaitingInput`, kind `question_pending`), so the session shows that it waits for a
  person, and every answer sent through the pipe is refused as `not_permitted` with a message
  that names the dialog: the Manager's, `--native-tui-auto-answer`'s, and a person's from the
  browser too, since the operator answers it at the agent's terminal. No `agent_question` card goes
  with the park, because a card would offer answers that are always refused.
- **A person can still answer it**, at the agent's terminal.

**Recognizing the dialog.** The agent's composer comes first: while the screen shows it, the agent
takes a message, and nothing above it is a dialog. The composer is read by the agent's
declaration, as a live upgrade's safe checkpoint reads it
([Live-Upgrades.md](Live-Upgrades.md)), and by its rows below the row in question: a prompt mark
with an edge above and below it, or a mark alone. A composer in its frame is one whatever text it
holds. Where the agent draws nothing around it (Codex), a pointer on a checkbox, a button, an
answer or a numbered option, with the dialog's text directly above it or another choice directly
below, is the dialog's own focus, not a composer.

A dialog has up to three parts: a short row of its own that names data use, data usage, data
sharing or data collection as whole words (agy's "Terms of Service & Data Use"); a checkbox row
at most eight rows below it that asks, in whole words, to agree, consent, share, improve the
product, or for telemetry, analytics, diagnostics, crash reports, usage data or training; and the
dialog's navigation footer (`Navigate` or `Toggle`). A frame drawn around rows (`│ … │`) and a
focus pointer before the box are skipped. When unsure, the recorder waits for the person. Each of
these is a dialog:

- **A heading and a checkbox**, with or without the footer. Above a numbered menu, the label has to
  be a consent phrase as below, or say that the person agrees.
- **A heading and the footer**, the checkbox not read.
- **A checkbox alone** when its label is a consent phrase: it asks to share or send the person's
  data, or agrees to. With the footer, or with "help improve", "I agree" is enough. A label that
  only names telemetry is an option of some question.
- **A yes/no menu or `[y/N]` prompt** whose question or answers ask for the person's data:
  numbered from 1, or two unnumbered answers with a pointer on one.

A round mark (`●`, `◉`, `○`) without a heading is a transcript's bullet, not a box, and a checkbox
without a heading above a numbered menu belongs to the agent's output.

A box with any mark in it (`[x]`, `[✔︎]`) reads as ticked, as do `☑`, `☒`, `◼`, `◉`, `●` and
`(•)`; `[ ]`, `☐`, `◻`, `○` and `( )` read as unticked. The recognizer is
`recognize_data_consent_dialog` (`crates/ah-scenario-format/src/agent_question/tui.rs`). The
question recognizer declines such a screen, so it never reaches the path that selects the focused
option. A safety prompt takes precedence, whatever the command it shows or the output above it
names.

Observed by: `an_agy_data_consent_dialog_gets_no_keys_and_waits_for_the_operator`
(`crates/ah-tui/src/native_tui_question_pipe.rs`), the tests of
`crates/ah-tui/src/record/own_input.rs`, `the_initial_input_waits_for_a_data_consent_dialog_to_go`
(`crates/ah-cli/tests/recorder_initial_input_waits_for_the_prompt.rs`, the recorder itself), and
`agy_data_consent_dialog_is_recognized` with the `data_consent` tests beside it
(`crates/ah-scenario-format/tests/agent_question_tui.rs`).

## Question Taxonomy (grounded in the agents' real tools)

A survey of the supported agents' actual question tools (captured request fixtures + the
`third-party/` source clones) shows the design must cover a real spread of shapes, not a
single one. The richest tools (Gemini CLI's `ask_user`, Claude Code's `AskUserQuestion`) ask
**several questions at once**, each with **typed options that carry labels + descriptions**
(Claude also a **`preview`** artifact); others are a single question with bare string options
(Cline `ask_followup_question`), schema-driven elicitation (Goose), approval-only
(ACP `session/request_permission`, OpenCode/Continue policy gates), or pure free-form/TUI
(Aider). Observed feature spread:

| Mechanism (file evidence)                                                                                 | Multi-Q       | Kinds                                               | Option fields                                                                              | Answer transport                                               |
| --------------------------------------------------------------------------------------------------------- | ------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------ | -------------------------------------------------------------- |
| Claude Code `AskUserQuestion` (captured fixture `agent-requests/claude-code/{2.1.77,2.1.137}/tools.json`) | 1–4           | single/**multi**-choice; free-form via auto-"Other" | `label`, `description`, **`preview`** (single-select), `header`, recommended-by-convention | structured tool result / TUI                                   |
| OpenAI Codex `request_user_input` (fixture `agent-requests/codex/*/tools.json`, **Plan-mode-only**)       | 1–3           | single-choice; free-form via auto-"Other"           | `id`, `label`, `description`, `header` (≤12 chars)                                         | structured tool result / TUI keystrokes                        |
| Gemini CLI `ask_user` (`gemini-cli/.../tools/ask-user.ts`, `confirmation-bus/types.ts`)                   | 1–4           | `choice` (single/**multi**), `text`, `yesno`        | `label`, `description`, `header`, `placeholder`                                            | structured (confirmation bus)                                  |
| Cline `ask_followup_question`/`ask_question` (`cline/sdk/.../tools/schemas.ts`)                           | 1             | single-choice + free-text fallback                  | bare strings (no id/desc)                                                                  | structured tool result (option # or text)                      |
| Grok `ask_user_question` (fixture `agent-requests/grok/0.2.73/request.json`)                              | 1+            | single/**multi**-choice; free-form via auto-"Other" | `label`, `description`, `header`, recommended-by-convention                                | structured tool result                                         |
| OpenCode `question` (fixture `agent-requests/opencode/{1.2.27,8.14.1}/tools.json`; **absent in 1.14.35**) | 1+            | single/**multi**-choice; free-form via auto-"Other" | `label`, `description`, `header`, recommended-by-convention                                | structured tool result                                         |
| Goose elicitation + tool-confirmation (`goose/.../message.rs`)                                            | schema fields | schema-form free/enum; approval                     | JSON-schema `enum` (no desc)                                                               | structured MCP/ACP (`Accept(json)`/`Decline`/`Cancel`)         |
| ACP `session/request_permission` (vendored `client.rs`) — **approval gate, NOT a question**               | 1             | approval only                                       | `optionId`, `name`, `kind` ∈ allow/reject × once/always                                    | structured JSON-RPC outcome                                    |
| Continue policy gates                                                                                     | —             | boolean approval                                    | n/a                                                                                        | structured bool; clarifying questions are plain assistant text |
| Aider `confirm_ask`/`prompt_ask` (`aider/io.py`)                                                          | 1             | y/n; free-form                                      | n/a                                                                                        | **TUI only**                                                   |

Key facts the registry must respect: **Claude/Gemini/Grok/OpenCode** support multi-select; only
**Claude** carries an option **preview/example**; **`id`** exists on Codex/ACP options but Claude
keys answers by question text and Cline by option index; **no agent** has an explicit
"recommended/default" _field_ (it's a first-option-`(Recommended)` label convention); the
genuine question tools (Codex/Claude/Grok/OpenCode) auto-add a free-form **"Other"** option that
carries `free_form` intent _inside_ a single/multi-choice call; confirmation/approval is a
_distinct structured form_ (ACP `request_permission`, Goose ToolConfirmation, boolean gates) that
is a **tool-approval capability, not an agent-initiated question**; and some agents (Continue,
Aider, and OpenCode ≥1.14.35 where `question` was removed) have **no structured
question-with-options channel** in the corresponding capture. Capabilities vary **version by
version** — see the fixture-grounded registry below.

## The `agentQuestion` Scenario Event

`agentQuestion` is an objectively-described timeline event: "at this point the agent asks the
user one or more questions." It is **agent-agnostic** and is translated to each agent's
**genuine** question tool at playback. Where an agent/version has no genuine tool that can
realize the question, the cell is **invalid** for that agent/version and is skipped as
inapplicable — the harness does **not** substitute another mechanism (e.g. a `request_permission`
approval gate) or silently collapse an unsupported shape. See §"Fixture-Grounded Capability
Registry & Validity (no substitution)" below.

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
bespoke one.

> **`confirmation` is not a `request_permission` gate.** A `confirmation`-kind `agentQuestion`
> models an **agent-initiated yes/no question** — the agent chooses to ask it through its genuine
> question tool. It is **not** the same thing as an ACP `session/request_permission` approval
> gate: that gate is a **client-mediated tool-approval** the client can auto-approve or ignore by
> configuration ([`Manager-Agent.md`](Manager-Agent.md) §autonomy, the `permissions`
> mandate category), and the agent did not "decide to ask" it. Earlier drafts of this
> spec mapped `confirmation` onto `request_permission`; that conflation is **corrected** in
> §"Fixture-Grounded Capability Registry & Validity (no substitution)". Pure approval-gate flows
> continue to be modeled by `agentPermissionRequest` ([`Scenario-Format.md`](Scenario-Format.md))
> as a **tool-approval** capability, tracked by the `permissions` category — never as a stand-in
> for an agent-initiated question. A `confirmation` `agentQuestion` is realizable only on an
> agent/version whose genuine question tool can express a yes/no question; otherwise the cell is
> invalid (§below).

## Fixture-Grounded Capability Registry & Validity (no substitution)

> **This registry is the question facet of a broader mode-aware capability model.** The
> per-agent, version-aware question capability described here is one facet of the general
> [`Agent-Capability-Model.md`](Agent-Capability-Model.md), which keys capability on
> `(agent, version, mode)` — because planning mode is orthogonal to asking questions (a
> tool like Codex `request_user_input` is available only in a specific mode) — and also
> describes newer modes/tools (`/goal`, `/loop`) and how to ENTER each mode. The plan is
> to fold this section's `AgentMode`/`classify` surface into that model's mode axis. The
> capability model's **`enterPlanMode` scenario event (CM0)** — a mode-transition event
> carrying agent-restriction metadata so one scenario serves many agents — is what lets
> **M12/M14** drive a real agent (e.g. Codex) into the mode where it renders its
> native-TUI question, without duplicating scenario files per agent.

The earlier "Per-Agent Mapping & Capability Degradation" model was **wrong in two ways** that
this section corrects:

1. It used the ACP `session/request_permission` **approval gate** as a stand-in for a
   `confirmation` question. `request_permission` is a **client-mediated tool-approval**
   (auto-approvable or ignorable by config; the `permissions` mandate category) — the
   agent did **not** decide to ask it, so it is **not** an agent-initiated question and must
   never be used as a question stand-in.
2. It **substituted and degraded** rather than declining: free-form/choice on a policy-gate
   agent became "assistant chat text", `multi_choice` silently collapsed to `single_choice`,
   and unsupported option fields were dropped with a `DegradationNote`. That makes a test claim
   an agent "answered a question" it never genuinely asked.

### Decision 1 — invalid, never substitute

A genuine **agent-initiated question tool** is a distinct capability the agent chooses to call
and presents as UI: Claude `AskUserQuestion`, Codex `request_user_input`, Cline
`ask_followup_question`, Gemini `ask_user`, Grok `ask_user_question`, OpenCode `question`. When a
scenario's `agentQuestion` **cannot be genuinely realized** on a given agent/version, the cell is
**INVALID** for that agent/version and the real-agent matrix **SKIPS it as inapplicable** — not
pass, not fail. Concretely, all of the following are **invalid** (no substitution, no collapse):

- **Cross-mechanism substitution is forbidden.** `confirmation` → `request_permission` (a
  permission gate is not a question), or free-form/choice → "assistant chat text", are invalid.
- **Silent shape-collapse is forbidden.** `multi_choice` on a single-choice-only tool (e.g.
  Codex `request_user_input`) is invalid; dropping an unsupported option field to force a fit is
  invalid.
- **No genuine tool ⇒ invalid.** A structured `agentQuestion` on an agent/version whose capture
  has no genuine question tool (Continue; Aider has only a TUI y/n and free-form prompt; OpenCode
  ≥`1.14.35` where `question` was removed) is invalid for that agent/version.
- **`confirmation` on Codex is invalid** — `request_user_input` has no yes/no shape, and a
  permission gate is not a question.
- **Pure `free_form` on Codex** is realizable **only** via the tool's genuine auto-added
  free-form **"Other"** single-choice option; a bare free-form text prompt is invalid.

What is **kept** is only **genuine intra-tool behavior the real tool actually performs** — most
importantly the auto-"Other" free-form option that Codex/Claude/Grok/OpenCode add inside a
single/multi-choice call. Supported cells drive the **genuine tool** (e.g. Codex
`request_user_input` in Plan mode); `request_permission` remains a **separate** tool-approval
capability, tracked by the `permissions` category, never a question.

### Decision 2 — an authored registry validated against the fixtures

The **source of truth** is a curated, per-agent, **version-aware capability registry** (proposed
type, landing in **M9** under `crates/ah-scenario-format/src/agent_question/`). It records, per
agent and version range:

- the **genuine agent-initiated question-tool name** (or _none_);
- the **question kinds** genuinely supported (`free_form` via auto-"Other", `single_choice`,
  `multi_choice`, `confirmation`);
- **constraints** — `plan_mode_only`, `max_questions`, `option_descriptions` supported, header
  character limit;
- the **answer transport** (structured tool result / TUI keystrokes).

A test (**M9**) asserts the registry stays **consistent with every captured
`agent-requests/{agent}/{version}/tools.json`**, failing if a version's fixture contradicts the
registry so a human updates the registry deliberately. Two assertions are needed, because
the survey only runs one direction: it checks registry claims against archives that **exist**,
so it can never see a version Agent Harbor installs that has **no** descriptor. A second test
walks the real window in `nix/agent-versions.nix` and requires EVERY in-window version of EVERY
agent — and every `<agent>-default` pin — to resolve to a descriptor, never
`UnknownAgentVersion`. This reuses the Agent-Request-Fixtures M2
helpers (`present_question_tools` / `extract_question_tool`, `TRACKED_QUESTION_TOOLS`) — see
[`Agent-Request-Fixtures.md`](Agent-Request-Fixtures.md), the fixture corpus + schema-drift check
that is the **validation substrate** for this registry. A proposed validity gate (**M9**)
`classify(agentQuestion, agent, version) -> Supported{mechanism} | Invalid{reason}` **replaces**
the `DegradationNote` substitution/collapse logic in `translation.rs`.

#### Version resolution is by CHANGE POINT, not by exact match

A version range in the registry is a **change point**: the capability holds from the version
where the tool schema appeared, until the next entry for the same agent. It is resolved exactly
the way the fixture corpus is resolved — newest entry at or below the version — because the
corpus is itself a change-point corpus: the projection in `request_recorder.rs` prunes any
version whose canonical tool schema equals the previous kept one, "because it resolves to the
previous change point at test time". Matching registry entries against the surviving fixture
directory names EXACTLY is therefore wrong by construction: every version between two change
points has no directory to match, resolves to `UnknownAgentVersion`, and has its scripted
question silently dropped.

Three cases stay outside the ranges:

- **A different artifact is a different line.** An `-acp` adapter build carries its own version
  numbering and its own capability (`v0.16.1-acp` has no `AskUserQuestion` while the CLI of that
  era does), so version order across the CLI and ACP lines is meaningless. A change-point range
  on one line never reaches the other, and `-acp` builds stay pinned to exact entries.
- **Below the baseline there is no evidence.** A version older than an agent's earliest change
  point resolves to nothing, the same way the corpus leaves a version before the first archived
  baseline unresolved rather than inventing a schema for it.
- **The driver entrypoint is not on the version axis at all.** Claude Code stamps the driver it
  is running under into each request (`cc_entrypoint=cli` interactively, `cc_entrypoint=sdk-cli`
  under the SDK/print path), and the two surfaces do not offer the same tools: the
  `2.1.187`-`2.1.207` `sdk-cli` captures dropped `AskUserQuestion` together with
  `EnterPlanMode`/`ExitPlanMode`, while the live `cli` surface at `2.1.272` declares all three.
  Every archive the recorder has produced is `sdk-cli`, but the native-TUI question path drives
  `cli`. No amount of version-axis resolution can recover that distinction, so the rule is:
  a capture from a foreign entrypoint can CONFIRM that a tool exists, but can never establish
  that it is ABSENT from the driven surface, and the registry is never silently re-grounded
  across the two. The fixture survey enforces exactly that asymmetry, and the proxy reconciles
  the resolved descriptor against each live request at playback — refusing the turn both when
  the registry has no descriptor for a build that declares the tool AND when it promises a tool
  the build does not declare. A wrong mapping is worse than a missing one, because a missing one
  fails closed; neither is allowed to be silent.

Ordering is deliberately more lenient than `semver`, because the pinned version strings are not
all semver: amp publishes `0.0.<epoch>-g<sha>`, cursor publishes zero-padded calendar ids like
`2026.09.28-64d2043`, and ACP builds carry a `v` prefix. The comparison takes the leading dotted
numeric run (compared numerically, so `0.21.10` > `0.21.9`) with the build tag as a tie-break,
and a test asserts it agrees with the authoritative chronological order in
`nix/agent-versions.nix` for every tracked agent.

### Corrected per-agent capability table (grounded in the actual fixtures)

Genuine question tools observed in the captured corpus. Capabilities are **version-aware**; the
authored registry pins the exact ranges and the fixture-validation test keeps it honest.

| Agent                    | Genuine question tool (fixture)                                                          | Kinds genuinely supported                                                             | Constraints                                              | Transport                     |
| ------------------------ | ---------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- | -------------------------------------------------------- | ----------------------------- |
| Codex                    | `request_user_input` (all `codex/*/tools.json`, incl. `-acp`)                            | `single_choice` (1–3); `free_form` via auto-"Other"                                   | **`plan_mode_only`**; `max_questions=3`; header ≤12      | tool result / TUI keystrokes  |
| Claude Code              | `AskUserQuestion` (`claude-code/{2.1.140,2.1.141,2.1.142}`; **absent in `v0.16.1-acp`**) | `single_choice`, `multi_choice` (1–4); `free_form` via auto-"Other"; option `preview` | header; recommended-first convention                     | tool result / TUI             |
| Gemini CLI               | `ask_user`                                                                               | `choice` (single/multi), `text`, `yesno`                                              | placeholder; header                                      | structured (confirmation bus) |
| Cline                    | `ask_followup_question`                                                                  | `single_choice` (1) + free-text fallback                                              | bare-string options (no id/description); no multi-select | tool result (option # / text) |
| Grok                     | `ask_user_question` (`grok/0.2.73`)                                                      | `single_choice`, `multi_choice`; `free_form` via auto-"Other"                         | header; recommended-first convention                     | tool result                   |
| OpenCode                 | `question` (`opencode/{1.2.27,8.14.1}`; **removed in `1.14.35`**)                        | `single_choice`, `multi_choice`; `free_form` via auto-"Other"                         | header; recommended-first convention                     | tool result                   |
| Goose                    | elicitation / tool-confirmation                                                          | schema-form free/enum (choice); confirmation via tool-confirmation                    | descriptions not representable in `enum`                 | structured MCP/ACP            |
| Continue                 | _none_                                                                                   | — (structured `agentQuestion` → **invalid**)                                          | —                                                        | —                             |
| Aider                    | _none_ (TUI `confirm_ask`/`prompt_ask` only)                                             | y/n + free-form via **TUI** (no structured options)                                   | **TUI only**; choice → **invalid**                       | TUI                           |
| ACP `request_permission` | **NOT a question** — client-mediated approval gate                                       | approval only (`permissions` category)                                                | auto-approvable/ignorable by config                      | JSON-RPC outcome              |

> **Honesty note — fixture ABSENCE needs interpretation.** A tool missing from a capture does
> **not** by itself prove the agent lacks the capability: the session may simply not have been in
> the enabling mode (Codex `request_user_input` is Plan-mode-only, so a non-Plan capture omits
> it; Claude `AskUserQuestion` is present in the CLI captures but absent from `v0.16.1-acp`,
> which may reflect the ACP build's tool surface **or** the capture conditions). Ground truth is
> therefore **fixtures + the documented capture conditions**, and the registry may need
> **targeted Plan-mode (or ACP-mode) captures** before an agent/version can be marked Supported.
> Earlier per-agent "no genuine tool" claims (Grok, OpenCode) were pre-fixture assumptions; the
> corpus in fact shows genuine tools in specific versions (`grok/0.2.73` `ask_user_question`,
> `opencode/{1.2.27,8.14.1}` `question`), which is exactly why the registry is **version-aware**
> and validated against the fixtures rather than authored once.

### Answer transports

Two answer transports exist and the harness picks per agent/runtime (mirroring the per-agent
transport policy in [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)):

- **Structured (tool result)** — when the agent asks via its genuine question tool, the answer is
  delivered as the structured tool result. This is the cleanest path and is preferred where the
  agent supports it.
- **TUI-driven** — when the agent only renders the question in its terminal UI, the answer is
  delivered by **simulating user input** through the recorder's `inject_message` PTY channel
  ([`ah-agent-record.md`](ah-agent-record.md)). This requires the TUI question model below.

### The transport dimension — declared ≠ reachable (M11)

The registry records _which tool an agent's core declares_. But a tool can **exist in an agent's
core (and appear in the captured tool-definition fixtures) yet not be surfaced over the transport
Agent Harbor actually drives the agent through** — because the adapter in between drops the
request and/or never routes the answer back. Declaration is not reachability. This is a distinct
axis from the answer transports above (which describe the _shape_ of a genuine answer): it records
_which channel AH drives the round-trip through_.

**M11** adds this dimension to the model:

- **`QuestionTransport`** — the channel AH drives the round-trip over: `Acp` (via an ACP adapter
  like codex-acp / claude-agent-acp) or `Native` (direct CLI/TUI).
- **`AgentCapability.surfaced_over`** — the transports over which the round-trip is **actually
  surfaced** (request reaches the client **and** the answer is routed back). This is a **transport
  fact NOT derivable from the tool-definition fixtures** (the tool _is_ declared), so it is
  authored from transport evidence and is deliberately **not** checked by the fixture-validation
  test.
- **`classify(agentQuestion, agent, version, mode, transport)`** is now **transport-aware**. After
  the tool exists + mode preconditions pass, if the `transport` is not in the matched capability's
  `surfaced_over`, classify returns `Invalid { TransportUnsupported { agent, transport } }` — it
  does **not** substitute and does **not** fall back. Ordering: `UnknownAgentVersion` →
  `NoGenuineQuestionTool`/`ApprovalGateOnly` → `PlanModeRequired` → **`TransportUnsupported`** →
  `TooManyQuestions` → `UnsupportedKind`.

**Worked example — Codex `request_user_input` over ACP.** The tool exists in codex-core and is
advertised in the ACP tool-definition fixtures (Plan-mode-only), yet the **codex-acp adapter
(≤ 0.16.0) does NOT surface the `RequestUserInput` event to the ACP client nor plumb the answer
back** — it warn-logs it as an "Unexpected event"; the upstream PR that would add it (#206) is
closed-unmerged as of the latest release v0.16.0. Since AH drives Codex over ACP, a genuine
`request_user_input` question is **unreachable over that transport**, even though the tool is
declared. So `surfaced_over` for Codex is `[Native]` only, and
`classify(<request_user_input>, Codex, "<acp-version>", Plan, Acp)` is
`Invalid { TransportUnsupported { Codex, Acp } }`, while the same call with `Native` is
`Supported`. This is exactly what lets AH **adapt behavior accordingly** — it will not attempt a
question an agent cannot surface over the current transport.

## Third-Party-Agent TUI Question Model

For TUI-driven agents, the harness needs more than byte capture: it must **recognize that a
question is on screen** and **drive it correctly**. This extends the existing native-TUI
parsing (the `native_tui_*` harness) with a question-detection model:

- **Detection** — from the vt100 screen model, recognize the agent's question UI (prompt text,
  the option list, the selection cursor, the input field) per agent. Each agent gets a small
  recognizer describing its question layout, validated against recorded real output.
  Codex numbered menus require at least two consecutive options and exactly one focused
  row; a lone `› N. text` transcript/composer row is not a question. Number prefixes require
  a dot followed by a space, so adjacent decimal/version output is not an option. Wrapped
  labels and indented descriptions belong to their option, preserving its physical row.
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

> **Not yet wired to production (see §"Status & Known Gaps").** As of today the recognizer/driver
> (`crates/ah-scenario-format/src/agent_question/tui.rs`) exists **only** as golden-tested pure
> functions with **no production caller**; the native-TUI runner
> (`crates/ah-agents/src/pty_running_agent.rs`) does not emulate a screen, does not call
> `recognize()`, and its `respond_to_permission` is a `NotSupported` TODO. Wiring this model into
> `PtyRunningAgent` — the screen-emulation → `recognize` → **park (M4)** → answer → `drive`
> keystrokes → `confirm_landed` → resume pipe — is the **M12** deliverable, with per-agent
> recognizer coverage realigned to the supported set in **M13** and real-agent native-TUI E2E in
> **M14**.

## Test Design

Following [`Designing-Automated-Tests.md`](../docs/contributors/Designing-Automated-Tests.md)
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
canonical scenario: the agent asks an `agentQuestion` through its **genuine question tool**, the
harness detects it (structured or TUI-driven), automates the `expectedAnswer`, and the test
asserts the agent received the answer and continued. The matrix drives the genuine tool for
**Supported** cells and **SKIPS Invalid cells as inapplicable** (per the validity gate in
§"Fixture-Grounded Capability Registry & Validity" — no substitution onto `request_permission`,
no silent shape-collapse). Lives under
[`tests/e2e-tests/acp-client-runs-scenario/`](../tests/e2e-tests/acp-client-runs-scenario/)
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

- **(a) auto-answer OFF for the category** (the mandate's set excludes the question's category):
  the test executor **simulates the human's answer** via the human answer path (the inline-card
  submit → `Session::deliver` seam of §Human Fallback) and asserts the real agent unblocks and
  continues. The Manager is **not** consulted.
- **(b) auto-answer ON for the category** (the mandate's set includes it): the test asserts the
  **manager-prompt golden matches** AND the real agent continues after the Manager-composed
  answer lands.

**What this adds over the current M2/M3/M8 tests (candid gap + correction note).** The existing
AQA M2/M3/M8 tests are real-agent E2E and are valuable, but they cover a **narrower** slice than
Layer 5 **and** — being written under the earlier substitution model — they drove an ACP
`session/request_permission` **approval gate**, not a genuine agent-initiated question:

- M2 (`agent_question_matrix_confirm.rs`) drives only the **confirmation/permission** shape via
  ACP `session/request_permission` and answers the real agent **via the harness's permission
  handler** — not via a Manager LLM decision, and not via a genuine question tool. Under the
  corrected model this is **tool-approval coverage** (the `permissions` category), being
  **reclassified** as such; it does not exercise genuine free-form/choice questions end-to-end.
- M3 (`manager_reply_multi_session_e2e.rs`) does route through the real Manager and asserts the
  prevented-halt count, but the Manager's decision is a **scripted answer to a
  `request_permission` gate**, not to a genuine question; it does not golden-snapshot the
  Manager's assembled prompt, nor run the auto-answer OFF ↔ ON matrix against the same scenario.
- M8 (`manager_golden_snapshot_e2e.rs`) golden-snapshots the assembled manager prompt and runs
  both auto-answer modes, but likewise parks on a held `request_permission` RPC — again an
  **approval gate**, not a genuine agent-initiated question.

These are being **reclassified**: their `request_permission` coverage is genuine and valuable as
**tool-approval** verification, but it is **not** genuine-question coverage. **M9** corrects the
capability model + matrix (skip invalid cells; stop treating `request_permission` as a question),
and **M10** adds the missing genuine-question E2E: a real Codex asks a genuine `single_choice`
`request_user_input` question in Plan mode, parks through the same seam, and is unblocked by the
answer (human path and Manager path with the M8 golden). See
[`Agent-Question-Automation.milestones.org`](../milestones/Agent-Question-Automation.milestones.org) M8–M10.

### Anti-patterns

- Faking the agent's question UI instead of driving the real one — defeats the purpose; the
  whole point is to prove we can drive each real agent.
- Blind keystroke sequences — always re-read the screen model to confirm each input landed.
- Real LLM/provider calls — script via the LLM API Proxy; only the LLM is mocked.

## Cross-References

- [`Scenario-Format.md`](Scenario-Format.md) / [`Scenario-Format.status.md`](../docs/archive/milestone-status/Scenario-Format.md) — where `agentQuestion` is added.
- [`Agent-Request-Fixtures.md`](Agent-Request-Fixtures.md) — the tool-definition fixture corpus + the M2 schema-drift check (`present_question_tools`/`extract_question_tool`/`TRACKED_QUESTION_TOOLS`) that is the **validation substrate** for the fixture-grounded capability registry (M9), keeping this spec's per-agent capability table honest.
- [`Manager-Agent.md`](Manager-Agent.md), [`Session-Lifecycle.md`](Session-Lifecycle.md) — the Manager-reply behavior and the delivery path under test.
- [`Configuration.md`](Configuration.md) — the `[manager] auto-answer` key (the mandate's category set: its trusted layers and its default).
- [`WebUI-PRD.md`](WebUI-PRD.md), [`Agent-Activity-TUI-PRD.md`](Agent-Activity-TUI-PRD.md) — the inline blocking-question card and inbox-on-stop human fallback.
- [`Notification-Routing.md`](Notification-Routing.md) — the `SessionAwaitingInput` → blocked-bucket / `WebUiInbox` inbox-on-stop path reused for stopped blocking questions.
- [`Prevented-Halts-Metric.md`](Prevented-Halts-Metric.md) — the metric the integration tests assert.
- [`ah-agent-record.md`](ah-agent-record.md) — the recorder `inject_message` PTY channel used for TUI-driven answers.
- [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md) — per-agent transport policy the answer transport mirrors.
- [`docs/contributors/Designing-Automated-Tests.md`](../docs/contributors/Designing-Automated-Tests.md) — the testing principles and harness map.

## Implementation

- [`crates/ah-manager-agent`](../crates/ah-manager-agent): Manager agent answering policy engine and automated resolution heuristics
- [`crates/ah-workflows`](../crates/ah-workflows): Workflow execution graphs and automated plan resolver
- [`crates/ah-core`](../crates/ah-core): Core prompt, question capture, and message routing primitives

## Key Integration Tests

- [`crates/ah-manager-agent/tests/auto_answer_boundary_m5.rs`](../crates/ah-manager-agent/tests/auto_answer_boundary_m5.rs): Automated question answering policy boundaries and user fallback
- [`crates/ah-manager-agent/tests/authoritative_requirements.rs`](../crates/ah-manager-agent/tests/authoritative_requirements.rs): Extraction and validation of requirements during question resolution
- [`crates/ah-manager-agent/tests/research_recommendations.rs`](../crates/ah-manager-agent/tests/research_recommendations.rs): Verification of recommendation logic for ambiguous developer questions
