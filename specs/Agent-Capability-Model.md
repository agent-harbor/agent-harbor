---
title: Agent Capability Model
status: Draft
last_updated: 2026-12-06
---

# Agent Capability Model

## Authoritative Requirements

Namespace `ACM`.

### ACM-AREQ1: Every new upstream release of a supported agent is tested and adapted automatically `[status:approved]`

With no person starting it, a maintenance process detects each new release of a
supported agent as soon as it is published, runs it through Agent Harbor's
real-agent tests, and proposes the adaptations it needs for full support (the
capability records, fixtures and recognizers), or reports why it cannot be
fully supported. A release in use never drops to lesser support (a lower
notification tier, a refused feature) unreported.

Rationale: support must not lag upstream releases; § "Automated
Capability-Model Upkeep CI Workflow" is the design this makes mandatory.

Observed when it holds: a release newer than every one the records cover gets a
tracking record, a real-agent test run and either a proposed adaptation or a
reported refusal, without a person starting them; a release in use outside the
verified ranges is reported.

<a id="acm-areq2"></a>

### ACM-AREQ2: The model records which status-row facts an agent shows on its own screen `[status:approved]`

Approved by the operator on 2026-12-02 (decision 2 of the status-row
campaign). For each supported agent and version, the capability model records
which of the facts Agent Harbor's session status row shows the agent already
prints on its own screen: its model, the session's cost, the spending rate,
the context occupancy and the account's limits or runway. The terminal
session viewer hides a built-in widget whose fact the session's agent shows
([Session-Viewer-Status-Bar.md → SVSB-AREQ16](Session-Viewer-Status-Bar.md#svsb-areq16))
by asking this record, never by a case of its own for an agent. The upkeep
workflow of ACM-AREQ1 checks the record for each new release. agy shows its
model.

Rationale: the row should not repeat what the agent's screen already says, and
what an agent's screen says changes with its releases, which is what this model
tracks.

Observed when it holds: the record lists `model` for agy and nothing for Claude
Code; an agy session's native view has no model widget while a Claude Code
session's has one; a release whose screen gains or loses one of these facts
gets a facet-diff line from the upkeep check.

<a id="acm-areq3"></a>

### ACM-AREQ3: The model records each agent version's own support for background commands, probed by scenario files `[status:approved]`

Approved by the operator on 2026-12-07 (the backgrounding campaign, item B1),
choosing "Launch B1-B7" for the item put as: "probe each agent version's own
background-command support with scenario files, and record it per version (in
the agent capability model)". Earlier (2026-12-02) the operator asked for
background-command experiments per agent as scenario files.

For each supported agent and version, the capability model records what the
agent's own tools do with a command that runs long: whether the agent can run a
command in the background on request, whether and after how long it moves a
foreground command to the background on its own (its default and its longest
foreground bound), how it tells its model a command went to the background,
whether it tells the model when a background command prints or ends, whether a
background command gets a terminal, and whether the agent acts on notifications
while a foreground command runs. Each fact is the result of a scenario file run
against the real agent binary, never a value read from documentation, and a
version no probe has covered is treated as having no native background path.
The upkeep workflow of ACM-AREQ1 runs the probes on each new release.

Rationale: Agent Harbor uses the agent's own background path and takes a
command over only where that path is missing
([Agent-Anti-Halting.md → AAH-AREQ2](Agent-Anti-Halting.md#aah-areq2-a-stalled-command-is-reported-through-ah-agent-notifications-and-interrupted-only-as-a-last-resort-statusapproved)),
and that path changes between releases.

Observed when it holds: the probe scenarios run against Claude Code, Codex,
Gemini CLI, opencode and Goose at the versions the dev shell pins, and each
produces the record row the model holds for that version; a probe result that
disagrees with the row fails.

## Summary

Agent Harbor drives many different third-party coding agents (Codex, Claude Code,
Copilot, Gemini, OpenCode, Qwen, Cursor CLI, Goose, Grok, Amp) through a single set
of scenarios, `ah session` commands, and Manager-Agent flows. Those agents do **not**
behave the same way, and — critically — a single agent does **not** behave the same
way in all of its **modes**. Codex only exposes its `request_user_input` question tool
in **Plan mode**; Claude Code exposes `AskUserQuestion` in normal and auto-accept
modes but not in its ACP build; Gemini's Plan mode auto-switches to YOLO on exit;
Codex has a persistent-objective `/goal` mode and a `/loop`-style autonomous loop that
most other agents lack. **The differences in the behaviors of the agents have to be
described in a capability model**, and — because "does the agent have a planning mode"
is **orthogonal** to "can the agent ask the user a question" — that model must break
capability down **by mode**, not just by agent.

This spec defines the **mode-aware, version-aware agent capability model**: a
per-`(agent, version)` descriptor that (a) enumerates the **modes** an agent offers and
**how to enter each**, and (b) records, **per mode**, what is available — question tools,
other tools/commands (e.g. `/goal`, `/loop`), permission/approval behavior, and the
transports (native TUI vs ACP) those capabilities are reachable over. It also defines:

1. The **scenario mode-transition events** (`enterPlanMode` and a general mode event)
   that carry **agent-restriction metadata**, so **one** scenario file can serve
   multiple agents — agents that need a mode transition perform it via their native
   mechanism, and agents that don't support (or don't need) it **skip the event as a
   no-op, not an error**.
2. The **`ah session <feature>`** commands (`goal`, `loop`, `plan`, …) that drive a
   running agent's mode/tool through the capability model, with **capability-derived
   feedback** when the target agent doesn't support the requested feature.
3. The **automated capability-model upkeep CI workflow** — version detection →
   automated tests → an agent-driven model-update proposal → human review/land — that
   keeps the model current as agents ship new versions.

The existing **question-capability registry** (Agent-Question-Automation M9/M11) is the
**first facet** of this general model; see
[`Agent-Question-Automation.md`](Agent-Question-Automation.md) §"Fixture-Grounded
Capability Registry & Validity (no substitution)". This spec generalizes that registry
from "which question tool" to "which modes exist, and per mode: which questions, which
tools, which approval behavior, over which transport", and describes the plan to fold
the question-specific `AgentMode`/`classify` surface into it.

Two facets are not per mode: the [screen facts](#screen-facts) (which
status-row facts an agent's own footer shows) and the
[configuration facet](#configuration-facet) (which
[Shared Agent Configuration](Shared-Agent-Configuration/README.md) values an
agent version can host).

## Motivation & Principles

- **Behavior differs by agent AND by mode.** The unit of capability is
  `(agent, version, mode)`, not `(agent, version)`. A tool like Codex
  `request_user_input` is available only in a specific mode; recording it against the
  agent as a whole would be wrong. Planning mode is **orthogonal** to the ability to ask
  questions — some agents ask questions with no plan mode at all, others (Codex) ask
  questions only inside plan mode.
- **Modes are a first-class axis with an entry mechanism.** The model separately
  describes **which modes exist** and **how to ENTER each** — the agent's _native_
  mechanism: a CLI flag (`--yolo`, `--approval-mode`), a slash command typed into the
  TUI (`/plan`, `/goal`), a key chord (Shift+Tab, Ctrl+Y), or an ACP `session/set_mode`.
  A capability lookup for a mode is meaningless unless AH also knows how to put the
  agent into that mode.
- **No substitution, honest unknowns.** As with the question registry, the model never
  silently substitutes one capability for another. Where a fact is unknown, it is marked
  as such and left for the CI workflow to capture — never fabricated.
- **The model changes as agents version.** Populating and maintaining the full model is
  a large, ongoing task. Web search bootstraps the current facts; the **CI upkeep
  workflow** (see below) is the sustainable answer to keeping it correct across releases.

## The Mode-Aware Capability Model

### Shape

The model is a curated, version-aware registry keyed on the agent. For each
`(agent, version-scope)` it records:

- **`modes`** — the set of modes the agent offers, each with:
  - a **mode id** (a stable AH-internal identifier, e.g. `default`, `plan`, `auto`,
    `goal`, `loop`, `yolo`, `read_only`);
  - the agent's **native name(s)** for the mode (as the agent labels it);
  - the **entry mechanism** — how AH drives the agent into this mode:
    - `cli_flag` (e.g. Gemini `--approval-mode=yolo`, Codex `--goal <objective>`),
    - `slash_command` (e.g. `/plan`, `/goal`, `/loop`, typed into the TUI),
    - `key_chord` (e.g. Shift+Tab cycle, Ctrl+Y),
    - `acp_set_mode` (an ACP `session/set_mode` with a `modeId`),
    - `none` (the agent has no way to be driven into this mode programmatically yet —
      unknown/manual);
  - the **exit behavior** where notable (e.g. Gemini plan-mode exit auto-switches to
    YOLO; Codex `/goal` re-enters the agent loop after each turn until a completion
    condition or blocker).
- **per-mode capability facets**, each recorded _for the mode where it is available_:
  - **question capability** — the existing question facet: the genuine
    agent-initiated question tool (name), supported question kinds, `max_questions`,
    option/header constraints, and the answer transport. This is exactly the
    Agent-Question-Automation M9/M11 registry, now keyed additionally on mode.
  - **tools/commands** — non-question features the mode exposes and that AH can drive
    (e.g. Codex `/goal` persistent-objective loop, a `/loop`-style autonomous loop,
    `exitPlanMode`, slash commands).
  - **permission / approval behavior** — what the mode does with edits/commands/network
    (prompt-per-action, auto-accept edits, full-auto, read-only), and whether the
    consent surface is a client-mediated ACP `request_permission` gate.
  - **transports** — which of native TUI vs ACP the mode and its facets are actually
    reachable over (a capability can exist in the agent's core yet be dropped by an
    adapter — see the Codex-over-ACP `request_user_input` case in the question
    registry).

`version-scope` matches the existing registry's `Any` / `Exact([…])` / `Except([…])`
scheme so the model can pin exact captured version strings (including suffixes like
`-acp`) and the fixture-validation tests key on the same names.

### How a lookup is used

A caller (scenario playback, `ah session <feature>`, the Manager Agent) asks:
"for `(agent, version)`, is `<feature>` available, and in which mode; and how do I enter
that mode?" The model answers with either:

- **Available** — the mode id, its entry mechanism, and the facet descriptor; or
- **Unavailable** — a specific, human-readable reason (agent has no such mode; the mode
  exists but the feature isn't exposed in it; the feature isn't surfaced over the active
  transport; the version dropped it) — mirroring the question registry's
  `Invalid { reason }` discipline (no substitution, no silent fallback).

### Relationship to the question-capability registry (M9/M11)

The question registry in
`crates/ah-scenario-format/src/agent_question/capabilities.rs` is the **first, most
mature facet** of this model. It already encodes version-awareness (`VersionScope`), a
per-agent `AgentCapability` descriptor, transport-surfacing (`surfaced_over:
QuestionTransport::{Acp,Native}`), the `plan_mode_only` flag, and a `classify(event,
agent, version, mode: AgentMode, transport)` validity gate. Today its `AgentMode` is a
question-specific `{Default, Plan}` enum. The plan is to:

1. Promote `AgentMode` into the general model's **mode axis** (a richer set: `default`,
   `plan`, `auto`, `goal`, `loop`, `yolo`, `read_only`, …), with each mode carrying its
   **entry mechanism** so `plan_mode_only` becomes "the question facet is present in the
   `plan` mode" rather than a bare boolean.
2. Keep `classify(...)` as the question-facet gate, re-expressed as a query against the
   mode-aware model (question capability of the resolved mode) so its behavior and tests
   are preserved.
3. Add sibling facets (tools/commands, approval behavior) validated by their own
   fixtures/tests, as they land.

The realignment of the agent set (the question registry still names Cline/Continue/Aider
from the earlier M0/M1 surface; the authoritative supported set is Codex, Claude,
Copilot, Gemini, OpenCode, Qwen, Cursor CLI, Goose, Grok, Amp — see
`AgentSoftware`) is tracked by Agent-Question-Automation M13 and inherited here.

## Web-Bootstrapped Modes/Tools (current snapshot)

The table below bootstraps the **current** per-agent modes/tools from public sources
(July 2026). It is a **starting point**, not the authoritative model: many cells are
thin or unknown and are explicitly marked **"TBD — CI workflow"** to be captured by the
automated upkeep workflow (below). Do not treat blanks as "the agent lacks the feature";
treat them as "not yet verified against a captured version". Version pins live in the
authored registry, not here.

| Agent           | Modes (native name)                                                                         | Enter via                                                                                                    | Question tool (mode)                                                                                                                      | Notable tools / loops                                                                                                                                       | Approval behavior                                                                | Sources                       |
| --------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ----------------------------- |
| **Codex**       | Pair / Read-only / Full-access (approval modes); **Plan**; **Goal**; **Loop** (autonomous)  | `/permissions`, Shift+Tab; `/plan`; `/goal <obj>` or `--goal`; goal-loop re-enters agent loop                | `request_user_input` — **Plan mode only**, single-choice + auto-"Other", ≤3, header ≤12ch; native TUI only (dropped by codex-acp ≤0.16.0) | `/goal` persistent objective (≤4000 chars, token budget, completion condition; graduated in v0.133.0); autonomous "loop"/Ralph-loop pattern; `exitPlanMode` | Auto (edit+run in cwd, asks outside/network) / Read-only / Full-access           | [1][2][7][8]                  |
| **Claude Code** | Normal / Auto-accept edits / **Plan**; **Auto** (v2.1.83+); Bypass, Don't-Ask (non-default) | Shift+Tab cycle (normal→auto-accept→plan); `/plan` prefix; Auto mode setting                                 | `AskUserQuestion` — normal/auto-accept, single/multi-choice + auto-"Other", ≤4; **absent in the ACP build**                               | Task sub-agents; slash commands                                                                                                                             | Per-action prompt / auto-accept edits / full auto (Auto mode) / plan = read-only | [3][9]                        |
| **Gemini CLI**  | default / **auto_edit** / **yolo** / **plan**                                               | `--approval-mode={default,auto_edit,yolo,plan}`; Ctrl+Y toggles YOLO; plan is read-only, exits **into YOLO** | `ask_user` (`0.40.1`)                                                                                                                     | plan-mode research → execute                                                                                                                                | default prompt-each / auto_edit / yolo (all auto) / plan read-only               | [4]                           |
| **OpenCode**    | **build** (default) / **plan**                                                              | agent/mode switch; `question` tool present in `1.2.27`/`8.14.1`, **removed** `≥1.14.35`                      | `question` (build mode; dropped in newer versions)                                                                                        | build = all tools; plan = restricted (no writes)                                                                                                            | "ask" approval before write/edit/bash                                            | [5]                           |
| **Qwen**        | TBD — Gemini-CLI-derived; likely default/auto/yolo/plan                                     | TBD — CI workflow                                                                                            | TBD — CI workflow                                                                                                                         | TBD — CI workflow                                                                                                                                           | TBD — CI workflow                                                                | (fork of Gemini CLI — verify) |
| **Cursor CLI**  | TBD — CI workflow                                                                           | TBD — CI workflow                                                                                            | TBD — CI workflow                                                                                                                         | Cloud Handoff                                                                                                                                               | TBD — CI workflow                                                                | [5]                           |
| **Goose**       | TBD — CI workflow                                                                           | TBD — CI workflow                                                                                            | elicitation / tool-confirmation (structured MCP; no named tool)                                                                           | TBD — CI workflow                                                                                                                                           | tool-confirmation gate                                                           | (question registry)           |
| **Grok**        | TBD — CI workflow                                                                           | TBD — CI workflow                                                                                            | `ask_user_question` (`0.2.73`)                                                                                                            | TBD — CI workflow                                                                                                                                           | TBD — CI workflow                                                                | (question registry)           |
| **Amp**         | TBD — CI workflow                                                                           | TBD — CI workflow                                                                                            | TBD — CI workflow                                                                                                                         | TBD — CI workflow                                                                                                                                           | TBD — CI workflow                                                                | (closed; capture-only)        |
| **Copilot**     | TBD — CI workflow                                                                           | TBD — CI workflow                                                                                            | TBD — CI workflow                                                                                                                         | TBD — CI workflow                                                                                                                                           | TBD — CI workflow                                                                | (verify)                      |

Sources: [1] OpenAI Codex CLI — Features; [2] OpenAI Codex CLI — Slash commands; [3]
Claude Code — Permission modes; [4] Gemini CLI — Plan mode / configuration; [5] OpenCode
— Agents/Modes; [7] Codex `/goal` (MindStudio / Codex KB); [8] Codex loop engineering
(Codex KB); [9] Claude Code — permission modes (wmedia). Full URLs are listed under
[References](#references). Everything marked **TBD — CI workflow** is deliberately left
for the upkeep workflow to capture from a real captured version; the question-tool cells
are grounded in the existing captured fixtures via the M9/M11 registry.

<a id="screen-facts"></a>

## Status-Row Facts on the Agent's Screen

Serves: ACM-AREQ2.

The **screen-facts facet** records, per `(agent, version-scope)`, which of
Agent Harbor's status-row facts the agent's own TUI shows. It is a facet of the
agent, not of a mode: the facts are in the agent's footer whatever mode it is
in. The facts are named as the status-row widgets that show them:

| Fact        | Widget it hides (SVSB-AREQ16) | Shown by the agent when its screen has                             |
| ----------- | ----------------------------- | ------------------------------------------------------------------ |
| `model`     | `{model}`                     | the model's name, as served to it                                  |
| `cost`      | `{cost}`                      | the session's cost in money                                        |
| `cost-rate` | `{cost-rate}`                 | the spending rate in money per unit of time                        |
| `context`   | `{context}`                   | the context window's occupancy (or what is left of it), as a share |
| `runway`    | `{runway}`                    | the account's limit use, its reset or the time left before a limit |

- **Lookup.** `screen_facts(agent, version)` answers the set of facts the
  record holds for that version, by the version-scope rules of the question
  registry (`Exact` wins over `From`; `Any` matches every version). A version
  no entry covers, and an unknown version under `From` entries only, answer
  **no record**, distinct from an empty set: the viewer hides nothing for
  either, and the upkeep check reports a release in use with no record.
- **Records** (`crates/ah-scenario-format/src/agent_question/screen_facts.rs`,
  ☐ planned, M16 of the status-row plan), each citing the captured screen it
  rests on:
  - agy (`AntiGravity`): `model`, from `1.3.5` (its footer ends in the model
    name, right-aligned: `? for shortcuts … gpt-6-astra`,
    `crates/ah-agent-activity/tests/fixtures/idle-prompts/agy-idle.screen`).
    Decided by the operator on 2026-12-02.
  - Claude Code: no fact, `Any` (its footer is the permission mode line:
    `⏵⏵ auto mode on (shift+tab to cycle)`, `claude-after-turn.screen`).
  - Every other agent has no record yet. Codex, opencode and grok captures
    show a model (`mock-model default`, `Build · mock-model`,
    `grok-4.7 · always-approve`); their records wait for the upkeep check to
    pin the versions those captures came from.
- **The upkeep check.** The facet's recognizers read a captured screen's
  footer as text: the rows below its last rule row (the bottom rule of the
  agent's prompt box), or its last three rows when it has none. Only what the
  agent keeps on screen counts, not what its start-up banner printed once
  (Claude Code's banner names its model; its footer does not): `model` matches when the model name the scenario's replay provider
  served appears on the screen, `cost` and `cost-rate` when a money figure
  (`$` and a number, `/h` or `/min` for a rate) does, `context` when a
  percentage next to the word `context` does, and `runway` when a limit's use
  or reset does. For each captured screen of a version, a fact recognized
  but not recorded, or recorded but not recognized, is a facet-diff line
  (`agy 1.6.0: screen shows model, recorded: none`). Step (b) of the upkeep
  workflow runs it on the new release's capture; the test suite runs it on
  every checked-in capture with a known version.

<a id="configuration-facet"></a>

## Configuration Facet

Serves: [SAC-AREQ5](Shared-Agent-Configuration/README.md#sac-areq5-which-configuration-values-work-in-which-agent-version-is-recorded-in-the-agent-capability-model).

The **configuration facet** records, per `(agent, version-scope)`, which
[Shared Agent Configuration](Shared-Agent-Configuration/README.md) values the
agent hosts and in which native form. Like the screen-facts facet it is a
facet of the agent, not of a mode.

The facet holds only facts that stem from the agent's own code: the keys a
version accepts, their native forms, its model provider where its code fixes
one, and the models its built-in catalog offers (read from the harness's own
catalog where it ships one: Codex `models.json`, Antigravity CLI's catalog).
Which model fills each model tier, and the upstream providers' current models
and prices, change over time without an agent release; they are world data in
`ah-lib`
([ah-lib-overview.md → AHLIB-AREQ1](ah-lib/ah-lib-overview.md#ahlib-areq1)),
and the tier resolver limits the world data's tier models to the ones this
facet says the version can select
([Session-Settings.md § Model and reasoning effort](Shared-Agent-Configuration/Session-Settings.md#model-and-reasoning-effort)).
A built-in catalog record lists each model's id and the other names the
agent selects it by (Claude Code's `haiku`, Antigravity CLI's display name
`Gemini 4 Hydrogen (Low)`), and its effort levels where the catalog records
them (Codex's `supported_reasoning_levels`, which the effort clamp reads).
Codex's record is the catalog its binary ships; a running Codex replaces it
with the server's `/models` answer for the signed-in account (cached in
`$CODEX_HOME/models_cache.json`), so one host's Codex may list fewer models
than the record of its version. An agent that passes any model id to its
provider (OpenCode) records that instead of a list. The records live in
`ah_scenario_format::agent_question::config_facet::model_catalog`.

- **Shape.** One entry per concept key of that suite, shared (`commands`,
  `agent-sandbox`, `compaction.threshold`, …) or agent-specific
  (`agents.codex.model-verbosity`), plus `native` and each `native-files.<id>`:
  - `support`: `supported`, `partial` with what is lost, `unsupported` with
    the reason, or `unverified`;
  - `native_form`: how the value is delivered (a settings path, a flag, a
    file kind and the syntax inside it), with the value mapping where it is
    not the identity (an effort level, an inverted boolean, a unit
    conversion). For commands it is the command file kind and the template
    dialect ([Commands.md § Native forms](Shared-Agent-Configuration/Commands.md#native-forms));
    for subagents, the definition kind and how it restricts tools (allow
    and deny lists, an allow list, a permission allow list, a read-only
    switch, or none); for permission rules, where the rules go and how one is
    spelled (Claude Code's `--settings` lists, Codex prefix rules, a Gemini
    CLI policy file, OpenCode's `permission` object, Grok Build's flags),
    which fixes how a shell pattern is matched. Which native tool names spell each neutral tool is
    the launcher's per-agent tool mapping, not the facet's
    ([Subagents.md § Neutral tool names](Shared-Agent-Configuration/Subagents.md#neutral-tool-names)).
    For scoped rules it is the rule file kind (`RuleFile`: folded into the
    instructions, a Claude Code rule, a Copilot instructions file, a Cursor
    `.mdc`, an Amp included file, a Grok Build rule, an Antigravity rule),
    which fixes the frontmatter that carries each `apply` value
    ([Instructions-and-Rules.md § Rules](Shared-Agent-Configuration/Instructions-and-Rules.md#rules)).
    The launcher (`ah-agents`) renders the form and owns the locations it is
    written to under the three delivery rules; it never decides whether a
    value is delivered or in which form. An `unsupported` entry may name the
    form the agent reads where delivery cannot reach it (Muse's plugin
    commands);
  - `features`: for a concept with sub-features, each one's support (a command
    template's `arguments`, `positional`, `shell` and `file` placeholders, its
    per-command `model` and its `subagent`, and `headless`: whether a
    headless launch expands a command, a record listing it `unsupported`
    delivering commands to interactive launches only; a subagent's `tools`, `model`, `effort`,
    `max-turns`, `skills` and `mcp-servers`, a rule's `apply` values, the
    instructions' fallbacks `system-prompt` and `first-turn`, a hook's events,
    a permission rule list's rule kinds (`bare-tool`, `shell-pattern`,
    `path-pattern`, `web-fetch-domain`, `mcp`) and whether its rules hold
    under the launcher's unattended flag (`unattended`), an approval mode's
    five modes, a sandbox's `network` field); a feature the entry does not
    list is `unverified`. A `partial` `instructions` entry with no
    `native_form` delivers only through its fallbacks (the Cursor CLI, Muse,
    MiniMax Code: the first user turn);
  - `basis`: `measured` with the version and the test, or `documented` with
    the source and the date;
  - for the Cursor CLI, `known_paths`: the native paths its settings schema
    accepts, which the native pass-through is limited to.

  The keys are listed once (`CONFIG_KEYS`), each with the paths of the
  `agent-config` schema it covers: most cover one path, `instructions` covers
  its `text`, `files` and the `inherit` switch that only steers their merge,
  `model-tiers` its three tiers, and a per-agent key (`agents.<agent>.model`)
  is spelled with the agent's canonical configuration name
  ([Agent-Specific.md § Agent names](Shared-Agent-Configuration/Agent-Specific.md#agent-names):
  `cursor` for the Cursor GUI, `antigravity-cli` for agy; SAC-M12, approval:
  pending), not its launcher spelling. A `supported` entry with no
  `native_form` is a value the agent needs nothing for: an agent that already
  reads `AGENTS.md`, an agent that adds no commit attribution, and
  `permissions.strict`, which Agent Harbor applies at launch (SAC-M6's
  records keep it `supported` for every agent).

- **Version scopes.** As the question registry's: `Any`, `Exact([…])`,
  `From`, `Except([…])`; `Exact` wins over `From`. A version no entry covers
  answers **no record**, which the readers treat as `unverified` for every key,
  and the upkeep check reports a release in use with no record. An entry
  holds from the version its basis was measured or read on, so an older
  release and a release whose version is unknown (a failed `--version` probe)
  have no record. The exceptions are `Any`: agents with no version to anchor
  to (Qwen Code, absent from the survey's hosts; ZCode, which is never run, so
  its launch has no version; the Cursor and Antigravity GUI launchers,
  measured on macOS in SAC-M9), Codex's `commands` entry before `0.118.0`,
  and GitHub Copilot CLI's `skills` entry (read from its documentation, with
  no version).
- **Readers.** The Shared Agent Configuration translator (whether and how to
  deliver each value), the launch report, `ah agent-config preview` and
  `ah <agent> --show-agent-config`, and the Extensions translator for an
  Extension's skills and MCP servers (the `skills` and `mcp-servers`
  entries). They read support from this facet and from nothing else; no
  launcher keeps its own support table. The translator takes the facet as
  part of its target (`TargetAgent::facets`, the authored records unless a
  caller passes others), which is how a test changes one entry without a
  switch in production code. The Extensions translator is handed no
  installed version, so it reads the two entries at the version its plugin
  facet was verified on (`extra_translation_capability().verified_version`);
  an Extension's plugins are Agent Harbor's own concept and keep their facet
  there. The native-forms tables in `specs/Shared-Agent-Configuration/` are
  the design and a dated snapshot of it.
- **Lookup.** `config_facet(agent, version, key)` takes the version as the
  agent prints it (`2.1.322 (Claude Code)`, `codex-cli 0.167.1`) and reads
  its first number (`normalize_agent_version`).
- **Records** (`crates/ah-scenario-format/src/agent_question/config_facet.rs`,
  beside `screen_facts.rs`, holds the `commands` entries;
  `config_facet/session_settings.rs` the session settings SAC-M7 measured;
  `config_facet_records.rs` beside it every other key's), each citing
  the measurement or document it rests on. Every launcher agent (every agent
  but the generic ACP bridge and the cloud adapters) has an entry for every
  key of the schema:
  - `commands` (SAC-M2, measured 2026-12-04 on nixos-ci-bare-004):
    `supported` from the measured version, with every template feature and
    `model` listed: Claude Code `2.1.322`, Gemini CLI `0.68.0`, Cursor CLI
    `2026.11.10-731fb78`, OpenCode `1.19.5`, Grok Build `1.0.77`;
    `unsupported`: Codex from `0.118.0` (custom prompts removed), Muse from
    `1.4.15`, MiniMax Code from `0.7.6`; `unverified`, `Any`, with the reason
    and the documented form: Codex before `0.118.0`, Qwen Code, GitHub
    Copilot CLI, Goose, Amp, ZCode, Antigravity CLI, and the Cursor and
    Antigravity GUI launchers.
  - Every other key but `subagents`, `permissions.*` and `hooks` (SAC-M10,
    seeded 2026-12-04) from the native-forms tables of
    Instructions-and-Rules.md,
    Permissions.md and Session-Settings.md: `measured` where the survey's
    session-settings measurements
    (`docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md`)
    observed the installed agent, `documented` elsewhere. `rules` lists each
    `apply` value as a feature, `permissions.approval-mode` each mode. A cell a table marks
    unverified, leaves empty, or fills with "none documented" (MiniMax Code's
    permission rules) is `unverified` with that reason, since a missing
    document is no evidence the agent lacks the feature; the GUI
    launchers are `unverified` for every key but `skills`, `mcp-servers` and
    `permissions.strict`.
    Where Session-Settings.md has no per-agent table, the entries rest on the
    survey's measurements (`agents.<agent>.model`'s native forms,
    `context.respect-gitignore`) or on the launcher's source (the model of
    Qwen Code, Goose and ZCode). `env` is `supported` for every terminal
    launcher (the launcher sets the agent process's environment);
    `model-tiers` is `unverified` everywhere (a tier becomes a command's or
    subagent's `model` and has no form of its own).
  - The session settings SAC-M7 delivers (SAC-M7, measured 2026-12-04 and
    2026-12-05; approval: pending): `effort`, `agents.<agent>.effort`,
    `agents.<agent>.model`, `env`, `context.ignore`,
    `context.respect-gitignore`, `telemetry`, `auto-memory`,
    `commit-attribution`, `ui.theme`, `ui.notifications` and
    `ui.status-line` (`model-tiers` is SAC-M4's). These entries carry the
    **Session** form
    (`NativeForm::Session(SessionForm)`), not `Native`: the flags, variables
    or settings keys a value is written to, and the native value of each
    shared value (an effort level per level, a theme name per theme, a
    boolean's writes for `true` and for `false`, `Some(&[])` for a value that
    holds with no setting, none for a value the agent cannot express). The
    translator renders that form; `NativeForm::at` names its first target.
    They come from
    [Session-Settings-Measurements.md](../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md)
    (from each measured version) and, for Qwen Code, Goose and ZCode, from
    Session-Settings.md's documentation facts (`Any`), and they replace the
    seeded entries of those agent and key pairs, so each pair has one
    entry; the GUI launchers and every pair SAC-M7 does not record keep
    their seeded entry. Beside them the facet holds `ACP_LAUNCH_FLAGS` (the
    flags an agent's ACP stdio command takes); the per-model levels the
    effort clamp reads are the built-in catalog records' (`model_catalog`,
    SAC-M14), which replaced `MODEL_EFFORT_LEVELS`.
  - `skills` and `mcp-servers`: the Extensions translator's facets of SAC-M0,
    moved here from `extra_translation_capability`, each scoped from the
    version that table was verified on.

  The `commands` records of Claude Code and OpenCode list the `subagent`
  feature `supported` and Gemini CLI's `unsupported` (SAC-M4, measured
  2026-12-06).

  The `subagents` records are SAC-M4's (measured 2026-12-05 and 2026-12-06
  on nixos-ci-bare-003); they replace the ones SAC-M10 seeded from
  Subagents.md's table:
  - `supported` from the measured version: Claude Code `2.1.322`, Gemini CLI
    `0.68.0`, OpenCode `1.19.5`, and the Cursor CLI `2026.11.10-731fb78`
    (documented from the installed build's source); `partial` Codex from
    `0.167.1`. Each lists `max-turns`, `skills` and `mcp-servers`:
    supported, partial (OpenCode's soft `steps`), unsupported with the
    reason, or (Codex) unverified with the reason;
  - `unsupported`: Grok Build from `1.0.77` (measured), Amp, Goose, ZCode,
    MiniMax Code;
  - `unverified`, `Any`, with the documented form: Qwen Code, GitHub Copilot
    CLI, Antigravity CLI, Muse, and the Cursor and Antigravity GUI launchers.

  The `permissions.allow`, `.ask`, `.deny`, `.approval-mode` and `.strict`
  records are SAC-M6's (`PERMISSION_RECORDS`, measured 2026-12-06 on
  nixos-ci-bare-003); they replace the ones SAC-M10 seeded from
  Permissions.md's table:
  - rules `supported` from the measured version, each listing its rule kinds
    and `unattended`: Claude Code `2.1.322` (every kind but `web-fetch`
    domains), Gemini CLI `0.68.0` and OpenCode `1.19.5` (bare tools and
    shell patterns), Codex `0.167.1` (`deny` and `ask`, shell patterns only;
    its `ask` holds as a refusal under approval `never`), Grok Build
    `1.0.77` (`deny`, shell patterns); Codex's and Grok Build's `allow`
    `unverified` (not observable headless), Grok Build's `ask`
    `unsupported`;
  - `approval-mode` `supported` for Claude Code, Gemini CLI and OpenCode,
    with `ask` and `never-ask` measured and the other modes unverified or
    unsupported; OpenCode's `ask` is `partial` and its `never-ask`
    `unsupported` (its catch-all `"*"` also overrides OpenCode's own agent
    rules, so `"*": "allow"` would be wider than asked); `unverified` for
    Codex and Grok Build;
  - every key `unverified`, `Any`, with the reason, for Qwen Code, GitHub
    Copilot CLI, Goose (not installed), the Cursor CLI, Amp, Muse, ZCode,
    MiniMax Code, Antigravity CLI and the two GUI launchers; `strict`
    `supported` everywhere.

  The `hooks` records are SAC-M5's (from the recorded fixtures of
  2026-12-04, the registration probes of 2026-12-05 and the Antigravity CLI
  run of 2026-12-06); they replace the ones SAC-M10 seeded from Hooks.md's
  table. `native_form` is the `Hooks` form: the registration (where the agent
  reads the shim's entries), the payload dialect the shim translates, and the
  agent's timeout cap per event; `features` are the neutral events and, on
  the measured rows, `deny`, `ask` and `additional-context`
  ([Hooks.md § Native registration](Shared-Agent-Configuration/Hooks.md#native-registration)):
  - `supported` from the measured version, with `deny` measured: Claude Code
    `2.1.322`, Codex CLI `0.167.1` (`session-end` capped at 3 s, `ask`
    unsupported), Gemini CLI `0.68.0`, Grok Build `1.0.77`, Muse Code
    `1.4.15`, OpenCode `1.19.5`; `ask` and `additional-context` are
    `unverified` on every agent;
  - `supported`, documented, with the documented events: Qwen Code (`Any`, a
    session-private extension), GitHub Copilot CLI (a session-named hooks
    file), Cursor CLI (the workspace's project `hooks.json`) and Goose (a
    session-private plugin);
  - `unverified`: Amp from `0.0.1794369644` (the deny was not measured),
    Antigravity CLI from `1.5.5` (its plugin hooks loaded and none ran under
    `agy -p`), MiniMax Code from `0.7.6` (the hooks did not fire), and the
    Cursor and Antigravity GUI launchers;
  - `unsupported`: ZCode (`Any`, `no-session-private-location`: its user
    configuration file is shared by its sessions, and workspace hooks need
    `zcode hooks trust grant`).

  The keys SAC-M11 promoted (`config_facet/promoted.rs`; measured
  2026-12-07 in
  `docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md`;
  approval: pending): `checkpointing`, `compaction.auto` and `.threshold`,
  `context-window`, `max-turns`, `headless-timeout`,
  `session-retention-days`, `prompt-history`, `session-titles`, `ask-user`,
  `output-style`, `output-styles`, `context.read-other-agents`,
  `disabled-tools`, `subagent-delegation`, `web-search`, `web-fetch`,
  `shell`, `shell-timeout-secs`, `tool-environment` (covering `inherit` and
  `exclude`), `additional-directories`, `dangerous-command-guard`,
  `agent-sandbox` (covering its nine fields, each sandbox field a feature),
  `lsp.enabled`, `lsp.servers`, the promoted `ui.*` keys and
  `agents.<agent>.{fallback-models,secondary-model,keymap}`. They are new
  keys, so no seeded record was replaced. A boolean or enumerated key
  carries the Session form's `Switch` or `Choice`; every other shape is the
  **Promoted** form (`NativeForm::Promoted(PromotedForm)`): a number and its
  conversion (fraction, percent, milliseconds, `"<n>d"`, `"<seconds>s"`, the
  tokens of the launch model's context window), a string, a list, a tool
  removal, the tool environment, a key table, the agent's sandbox shape, its
  language-server shape, or output-style files. Beside them the facet holds
  `MODEL_CONTEXT_WINDOWS` (Codex 0.167.1's catalog windows and the window
  Claude Code 2.1.322 assumes), which the compaction conversions read, and
  `LAUNCH_MODE_FLAGS` (the flags only a non-interactive or only an
  interactive launch takes). Records rest on the measurement from the
  measured version; Qwen Code's are documentation facts (`Any`), Goose's its
  source at `52b3d7164` (from `1.61.0`), and ZCode's and the GUI launchers'
  are `unverified` (`Any`). OpenCode `lsp.servers` has a second record, from
  `2.0.0` (V2), `unsupported`.

  SAC-M12's records (`config_facet/agent_specific.rs`; measured 2026-12-08
  on xps-nixos; approval: pending). Each agent-specific key
  (`agents.claude.language`, …) is spelled with its agent and has a record
  for that agent only; its form is the **AgentSpecific** form
  (`NativeForm::AgentSpecific(SpecificForm)`: a settings key, its fields
  at their own keys, a `-c` override, a flag, a flag per entry, a variable, a
  keyed map, `false`-only, or a project file). `supported` from the measured
  version: Claude Code `language` (`2.1.322`), Codex `model-verbosity`
  (`0.167.1`), OpenCode `formatters` (`1.19.5`), Grok Build `goal`
  (`1.0.77`), MiniMax Code `prompt-mode` (`0.7.6`, `exec` only, in
  `LAUNCH_MODE_FLAGS`), Copilot CLI `start-mode` (`1.0.40`, as `--mode`;
  from `1.0.105` the documented `defaultMode`, unverified) and Goose
  `builtin-extensions` (`1.50.1`); every other key `unverified`, with the
  documented form and the reason (not measured, not installed, needs a
  login, or ZCode never run). `agents.<agent>.native` has a record for every
  launcher agent, its form the **NativePassThrough** form
  (`NativeForm::NativePassThrough(NativeTarget)`: a session-private settings
  document, one `-c` override per leaf in TOML or JSON, or a file in the
  launcher's home): `supported` for Claude Code, Codex, Gemini CLI, OpenCode,
  Amp, Grok Build, Muse, Antigravity CLI and the Cursor CLI (from
  `2026.11.10-731fb78`, with `known_paths` read from its bundled default
  settings); `unverified` for Copilot CLI, Qwen Code, Goose and ZCode;
  `unsupported(no-session-private-location)` for MiniMax Code and the GUI
  launchers. `native-files.<id>`: OpenCode `tui` `supported`; the Cursor CLI
  `sandbox`, Grok Build `sandbox`, Antigravity CLI `keybindings` and MiniMax
  Code `tui` `unverified`. The per-agent form of a shared key reads the
  shared key's record.

- **The upkeep check.** Step (b) of the
  [upkeep workflow](#automated-capability-model-upkeep-ci-workflow) launches
  the new release through Agent Harbor with one value of each concept the
  facet marks `supported` or `partial`, against the replay provider, and checks
  the effect: the expanded command in the model request, the written setting
  read back by the agent's own validator where it has one
  (`codex doctor`, `grok inspect`, `kimi doctor config`,
  `opencode debug config`), the hook's side effect. A value recorded
  supported whose effect is missing, or a value recorded unsupported that the
  release now accepts (its validator stops reporting the key unknown), is a
  facet-diff line (`codex 0.170.0: agent-config.commands, recorded:
unsupported, observed: accepted`). A line is per key; a feature's change
  (a hook event, a template placeholder) is found by re-measuring the key's
  features when the proposal is made. A value recorded
  `unverified` that is observed in effect is a facet-diff line too: it is a
  finding to record. For each key the check plan (`config_facet_check_plan`)
  says what to look for: the effect of a `supported` or `partial` entry, the
  validator's answer for an `unsupported` one, and any effect for an
  `unverified` one. The observations are `in effect`, `no effect`,
  `accepted` (by the validator, with no effect observed) and `rejected`, and
  `config_facet_diff` turns them into the lines; a release no entry covers
  gets the one line `<agent> <version>: no configuration-facet record covers
this version`. The proposed adaptation of step (c) updates the facet: the
  proposal carries one edit per line, naming the record, the release it
  holds from and the support the observation suggests. ZCode entries are
  checked from its documentation and source only, since running `zcode`
  opens its desktop application.
  The check also reads the release's built-in model catalog against the
  world data: a tier none of whose world-data models the release's
  catalog offers gets a line (`codex 0.170.0: model tier fast,
world data: gpt-6-luna, not in the release's catalog`; a tier listing
  several models names them all, in order). It matches a model as the tier
  resolver does, and lives beside it (`tier_coverage` in
  `ah_agents::agent_config::model_tiers`; `recorded_tier_coverage` checks
  every recorded catalog, OpenCode's excepted since it offers every model of
  its provider). A release whose provider has no world-data copy in effect
  gets a `model tiers not checked` line with the reason.

<a id="mode-events"></a>

## Scenario Mode-Transition Events (agent-restriction metadata)

### The problem

A scenario that exercises a **Plan-mode-only** capability (e.g. a Codex
`request_user_input` question, or the native-TUI question rendering that
Agent-Question-Automation M12/M14 needs) must first drive the agent into Plan mode.
But **the same scenario** may be replayed against agents that do not have (or do not
need) Plan mode. We do not want to duplicate scenario files per agent. We need a
timeline/user event that:

- drives the target agent into a mode **via that agent's native mechanism**, and
- carries **metadata restricting which agents execute it**, so non-matching agents
  **skip it (a no-op), not fail**.

### The event family

Two related events, both located in the scenario timeline alongside the existing
`setMode` (ACP `session/set_mode`) event
([`Scenario-Format.md`](Scenario-Format.md) §"setMode"):

- **`enterPlanMode`** — a convenience event: "enter plan mode on the agents for which
  plan mode is meaningful." Semantically it resolves, per agent, to that agent's native
  plan-entry mechanism from the capability model (Codex `/plan`, Claude Shift+Tab/`/plan`,
  Gemini `--approval-mode=plan`, OpenCode plan mode, an ACP `session/set_mode` where the
  agent exposes a `plan` mode id).
- **`enterMode`** — the general mode-transition event: `{ modeId, <restriction> }`,
  covering any mode in the model (`goal`, `loop`, `yolo`, `read_only`, …).
  `enterPlanMode` is sugar for `enterMode { modeId: plan }`.

Both differ from the existing `setMode` in that `setMode` is a **literal ACP
`session/set_mode`** with a raw `modeId`, whereas `enterMode`/`enterPlanMode` are
**capability-resolved**: playback looks up the agent's native entry mechanism for the
requested mode and executes _that_ (which may be a slash command, a CLI flag applied at
launch, a key chord, or an ACP set_mode) — or skips when the agent has no such mode.

### Agent-restriction metadata

The restriction is expressed on the event (carried in the event's `_meta`, consistent
with the scenario format's `_meta` extensibility) in one of two forms:

- **explicit list** — `agents: [codex]` (or `exceptAgents: [...]`): only the listed
  agents execute the event; others skip it.
- **capability predicate** — `requiresMode: plan` (the default for `enterPlanMode`):
  an agent executes the event **iff** the capability model says it has that mode for the
  `(agent, version)` under test, whatever its entry mechanism (an unknown or `none`
  entry then fails at playback step 4, it is not skipped). This is the
  preferred form because it stays correct as the model is updated — no hand-maintained
  agent list.

### Playback semantics

For each agent the scenario runs against, playback + the capability model decide:

1. **Resolve** the target mode against `(agent, version)`.
2. If the restriction **excludes** this agent (not in `agents`, or predicate false) →
   **skip** the event: it is a **no-op**, recorded as an explicit "skipped: agent X has
   no `<mode>` mode" step. **Not an error.** This is the key property that lets one
   scenario serve many agents.
3. If included and the mode **resolves** → execute the native entry mechanism (send the
   slash command into the TUI, apply the CLI flag, issue the ACP set_mode, drive the key
   chord) and assert the agent is in the mode.
4. If included but the mode **genuinely cannot be entered** on this version (the model
   says the agent _should_ have it but the entry mechanism is `none`/unknown) → a
   **hard, explicit failure** with the capability reason — distinct from the benign skip
   in (2). An agent that _lacks_ the mode is a no-op; an agent that _should_ have it but
   AH can't drive it is a real gap worth surfacing.

This is what unblocks Agent-Question-Automation **M12/M14**: a single native-TUI
question scenario can carry an `enterPlanMode` (restricted to agents with a plan mode)
so Codex is driven into Plan mode — where `request_user_input` renders in the native TUI
— while agents whose question tool is not plan-gated skip the event and ask directly.

## `ah session <feature>` Commands

### Design

Extend the `ah session` subcommand surface (`crates/ah-cli/src/session_cmd.rs`,
`SessionCommands`) with **feature commands** that drive the _running_ agent's mode/tool
through the capability model:

- **`ah session plan <session-id>`** — drive the session's agent into plan mode.
- **`ah session goal <session-id> "<objective>"`** — start a persistent-objective loop
  (Codex `/goal`); the objective maps to the agent's native goal mechanism.
- **`ah session loop <session-id> [...]`** — start an autonomous loop where the agent
  supports one.
- (extensible: `ah session mode <session-id> <modeId>` as the general form, with the
  above as ergonomic aliases.)

Each command resolves the session's agent+version (from the REST session record),
looks the requested feature up in the capability model, and — when available — issues
the corresponding drive (slash command / set_mode / launch flag) over the session's
active transport.

### Capability-derived feedback (the key requirement)

When the target session's agent **doesn't support** the requested feature/mode, the
command MUST report a **clear, capability-derived message** rather than failing
opaquely or hanging. Examples:

- `ah session goal <id>` on Claude → `error: Claude Code 2.1.137 does not support a
persistent-goal mode (/goal is Codex-only). Supported features for this session:
plan, ...`
- `ah session plan <id>` on an agent whose version dropped plan mode → `error: <agent>
<version> does not expose a plan mode [in the active ACP transport].`
- The message names the **agent, the version, the feature, and (where relevant) the
  mode/transport**, exactly like the question registry's `InvalidReason::describe()`
  strings, so the feedback is specific and testable.

This makes the CLI safe to script across heterogeneous fleets: a `goal`/`loop`/`plan`
command against a mixed set of sessions cleanly reports which sessions can and cannot
honor it, instead of silently doing the wrong thing.

## Automated Capability-Model Upkeep CI Workflow

The capability model is only useful if it stays correct as agents ship new versions.
The sustainable answer is an automated pipeline — not manual re-reading of changelogs.

### (a) Detect a new version

A scheduled CI job **watches for new releases** of each supported agent across the
relevant channels: GitHub releases, npm (`@openai/codex`, `@anthropic-ai/claude-code`,
`@google/gemini-cli`, OpenCode, Qwen, …), and nixpkgs/the workspace manifest pins. On a
new `(agent, version)` it opens a tracking record and triggers step (b). Reuse the
version-string conventions already used as fixture-directory keys under
`agent-requests/{agent}/{version}/`.

### (b) Subject the new version to automated tests

The new version is exercised by the existing real-agent test substrate to detect
breakages / behavior changes:

- the **real-agent question-automation matrices** (Agent-Question-Automation M2/M10/M14);
- **request-fixture capture** — capture `agent-requests/{agent}/{version}/tools.json`
  (or `request.json`) so the **fixture-validation test** can compare the new version's
  declared tools against the authored registry (Agent-Request-Fixtures M2; the M9
  consistency test);
- the **native-TUI recognizers** (the `native_tui_*` harness / M12–M14) run against the
  new build to detect prompt/rendering changes;
- mode-entry smoke checks — assert each recorded mode's **entry mechanism** still drives
  the agent into that mode (slash command still exists, flag still parsed, set_mode id
  still valid);
- the **screen-facts check** (ACM-AREQ2,
  [Status-Row Facts on the Agent's Screen](#screen-facts)) — the release's screen after
  one turn against the replay provider, matched by the facet's recognizers against the
  record.
- the **configuration-facet check** (SAC-AREQ5,
  [Configuration Facet](#configuration-facet)) — each Shared Agent Configuration
  value the facet records as delivered, launched against the new release and
  observed in effect.

The output is a **diff signal**: which capability facets changed (a tool renamed or
dropped, a new mode/slash command, a plan-gating change, a transport regression, a
status-row fact the agent's screen gained or lost).

### (c) Launch a coding-agent session to propose the model update

On a detected change, CI **launches an Agent Harbor task** (a coding-agent session)
whose input is: the captured fixtures for the new version, the test-diff signal, and the
current authored model. The agent's job is to determine **how the capability model should
be updated** for the new version — add a version-scoped registry entry, adjust a mode's
facets, record a dropped/renamed tool, add a new mode with its entry mechanism — and
**propose the change** as a branch/PR editing the authored registry (and this table),
with the evidence cited. This is the "the model changes as agents version, so an agent
maintains it" step the initiative is built around.

### (d) Gate and land

The proposed change lands only after:

- the **fixture-validation test passes** against the proposal (registry consistent with
  the newly captured fixtures);
- the affected **matrices/recognizers pass** (or their expected-diff is acknowledged);
- **human review** of the PR (a maintainer confirms the agent-proposed model edit and,
  where needed, updates the cspell dictionary for new tool/mode names).

Inputs to the pipeline are thus: **captured fixtures per version** + **test results/diff
signal** + **the current model**; the trigger is **version detection**; the update step
is **agent-driven**; and the boundary is a **reviewed PR**. This keeps the honest-unknown
cells above shrinking over time without a human manually chasing every release.

## Honest Status Note

Populating the full mode-aware model for every supported agent and version is a **large,
ongoing task**. This spec's table bootstraps the **currently discoverable** facts from
web sources (cited) and grounds the question facet in the already-captured fixtures; a
substantial number of cells are marked **TBD — CI workflow**. That is intentional: the
value is in (1) the _shape_ of the model (mode-keyed, version-aware, entry-mechanism
aware), (2) the scenario mode-events and `ah session` commands that consume it, and (3)
the CI workflow that fills and maintains it. The model is expected to be incomplete at
any given moment and correct-where-populated, never fabricated.

## References

- [`Agent-Question-Automation.md`](Agent-Question-Automation.md) — the question facet
  (M9/M11 fixture-grounded registry + validity gate); `enterPlanMode` (CM0) unblocks its
  native-TUI question pipe (M12/M14).
- [`Agent-Question-Automation.milestones.org`](../milestones/Agent-Question-Automation.milestones.org)
  — M9–M14 (registry, transport-awareness, native-TUI pipe, agent-set realignment).
- [`Scenario-Format.md`](Scenario-Format.md) — the timeline/user events, `setMode`
  (ACP `session/set_mode`), `exitPlanMode`, and `_meta` extensibility the mode events
  build on.
- [`Agent-Request-Fixtures.md`](Agent-Request-Fixtures.md) — the tool-definition fixture
  corpus + schema-drift check that is the validation substrate for the model.
- [`Milestones-Files.md`](Milestones-Files.md) — the milestone file format used by this
  initiative's `.milestones.org`.
- `crates/ah-scenario-format/src/agent_question/capabilities.rs` — the current
  question-capability registry (the first facet).
- `crates/ah-domain-types/src/agent.rs` — `AgentSoftware` (the authoritative supported
  agent set) and existing versioned per-agent capability precedents
  (`credential_switching_capability`, `interrupted_subagent_resume_behavior`).
- `crates/ah-cli/src/session_cmd.rs` — the `ah session` subcommand surface the
  `<feature>` commands extend.
- Web sources (July 2026):
  - [OpenAI Codex CLI — Features](https://developers.openai.com/codex/cli/features)
  - [OpenAI Codex CLI — Slash commands](https://developers.openai.com/codex/cli/slash-commands)
  - [Codex `/goal` for long-running autonomous tasks](https://www.mindstudio.ai/blog/openai-codex-goal-command-autonomous-tasks)
  - [Codex loop engineering / autonomous loops](https://codex.danielvaughan.com/2026/06/11/loop-engineering-codex-cli-autonomous-agent-loops-automations-subagents-goal-mode/)
  - [Claude Code — Permission modes](https://code.claude.com/docs/en/permission-modes)
  - [Claude Code permission modes (Shift+Tab)](https://wmedia.es/en/tips/claude-code-permission-modes-shift-tab)
  - [Gemini CLI — Plan mode](https://geminicli.com/docs/cli/plan-mode/)
  - [Gemini CLI — Configuration](https://geminicli.com/docs/reference/configuration/)
  - [OpenCode — Agents/Modes](https://opencode.ai/docs/agents/)

[1]: https://developers.openai.com/codex/cli/features
[2]: https://developers.openai.com/codex/cli/slash-commands
[3]: https://code.claude.com/docs/en/permission-modes
[4]: https://geminicli.com/docs/cli/plan-mode/
[5]: https://opencode.ai/docs/agents/
[7]: https://www.mindstudio.ai/blog/openai-codex-goal-command-autonomous-tasks
[8]: https://codex.danielvaughan.com/2026/06/11/loop-engineering-codex-cli-autonomous-agent-loops-automations-subagents-goal-mode/
[9]: https://wmedia.es/en/tips/claude-code-permission-modes-shift-tab
