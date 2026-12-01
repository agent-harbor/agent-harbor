# Activity View Fidelity

> **Status:** Draft. The areqs below record operator request R19 (2026-11-05,
> relayed by the `agent-upgrades` manager). The operator stated the intent in
> the words quoted under [Source](#source). No human has yet confirmed the
> wording of the individual areqs, so each carries `[status:proposed]` until
> they do. Evidence: [Activity-View-Fidelity-Audit-2026-11-05.md](../docs/audits/Activity-View-Fidelity-Audit-2026-11-05.md).
> Milestones: [Activity-View-Fidelity.milestones.org](../milestones/Activity-View-Fidelity.milestones.org).

The activity views (AH TUI Agent Activity, WebUI activity timeline, Electron,
which embeds the WebUI) are structured renderings of a session that a third-party
agent (Claude Code, Codex, Gemini CLI, OpenCode, Antigravity, ...) runs in its own
native TUI. This spec says what the structured rendering must not lose.

## Source

Operator, 2026-11-05: "The activity is quite broken now. I suggest that some
agent is tasked with evaluating that the screens that we show for various states
of the third-party native TUI don't lose information. This is again easily done
with scenario files I think and in fact I think we already have this sort of
golden snapshot tests, but perhaps they were not critically evaluated for the
quality of the preservation of the displayed information (typically our UI
should show something similar to the native TUI, but with more geek/power-user-
friendliness posture)."

## Authoritative Requirements

Namespace `AFID`. Each areq applies to every activity view: the AH TUI Agent
Activity view, the WebUI activity timeline and Electron.

### AFID-AREQ1: The activity view preserves everything the native TUI shows `[status:proposed]`

For every state in [Native States](#native-states), each fact the agent's own
TUI displays at that moment is also available in the activity view, in a form at
least as detailed as the native one.
_Why:_ the operator expects the activity view to be at least as informative as
the screen it replaces. _Observed by:_ the per-state checklist test of
AFID-AREQ5
passing for every state and supported agent.

### AFID-AREQ2: Power-user posture: more detail, never less `[status:proposed]`

Where the native TUI abbreviates (collapsed tool output, a summarised sub-agent,
a hidden argument, a rounded token count), the activity view gives access to the
full value: complete tool arguments, complete tool output, exact timestamps and
durations, identifiers, token and cost counts. Compact presentation is fine if
the full value is one gesture away.
_Why:_ the operator wants a "geek/power-user-friendly posture". _Observed by:_
checklist items that name an expandable full value (see the per-state tables)
and the test that expands it.

### AFID-AREQ3: Nothing is dropped or truncated silently `[status:proposed]`

Content the view cannot show at once (cards that do not fit the viewport, output
beyond a row budget, long lines) is marked as such (a count, an ellipsis with a
way to expand, or scrolling), never omitted without a trace.
_Why:_ a reader cannot tell missing information from information that never
existed. _Observed by:_ tests that overfill the viewport and assert the marker.

### AFID-AREQ4: Order and attribution follow the native session `[status:proposed]`

Events appear in the order the native session shows them. Each is attributed to
its true source: the user, the assistant, a thought, a tool, or a named sub-agent.
A tool result is shown with the call that produced it. A user prompt is not
presented as a thought, and a final reply is not presented as a thought.
_Why:_ misattribution is information loss that looks like information.
_Observed by:_ checklist items for order and source; sub-agent and tool-join tests.

### AFID-AREQ5: Golden tests assert preservation, not last output `[status:proposed]`

A golden or snapshot test for an activity view pairs the activity capture with
the native capture of the same moment, and asserts a checklist of facts derived
from the native screen. Matching the previously accepted output is not enough to
pass. A missing golden fails the test in CI instead of being created. A golden
that fails its checklist cannot be accepted by regenerating it.
_Why:_ the existing goldens were accepted while losing information.
_Observed by:_ the checklist harness (milestone AF-M1), and a test that
deliberately drops a checklist item and expects a failure.

### AFID-AREQ6: Every state is covered for every supported agent `[status:proposed]`

For each supported agent, each state in [Native States](#native-states) has a
scenario with a native terminal capture and the paired checklist, or an
explicit, dated entry in the coverage table naming why it cannot (for example
the agent has no such state).
_Why:_ untested states are where information disappears unnoticed. _Observed
by:_ the coverage test that reads the scenario directory and fails on a gap with
no entry.

### AFID-AREQ7: Indicators are truthful `[status:proposed]`

A value the view cannot know is shown as unknown, not as a plausible default.
No hard-coded timestamps, no `0%` context without data, no `RUNNING` after the
native TUI shows completion.
_Why:_ the audit found fixed `14:22` timestamps and `Context: 0%` with no token
data. _Observed by:_ tests with a controlled clock and with absent usage data.

## Native States

A native state is a screen the agent's TUI can be in. The tables below are the
design: each row lists what the native screen shows (the facts a checklist item
checks) and where the full value must live. They are written from the
captures in `crates/ah-tui/tests/fixtures/dual_ui/` and the audit; rows for
agents without a capture are to be completed when that capture is recorded
(milestone AF-M7). Each fact is a checklist item `<state>.<fact>`.

| State               | Native screen facts                                                                   | Activity view must show                                                                           |
| ------------------- | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `header`            | model name, billing/plan mode, working directory, agent version                       | all of them, in a session header                                                                  |
| `user_prompt`       | the submitted prompt text, multi-line intact                                          | an entry attributed to the user, at its place in order, at every later moment                     |
| `thinking`          | reasoning text or the "thinking" indicator, elapsed time, token arrow count           | the text (or the indicator), elapsed, tokens                                                      |
| `status_line`       | spinner verb, elapsed seconds, token counter, `esc to interrupt`                      | live status with elapsed and tokens, the interrupt affordance                                     |
| `tool_call`         | tool name, full arguments, running or finished state, exit status                     | name, full arguments (all tools, not only shell), state, exit status                              |
| `tool_output`       | output lines, collapse marker (`+N lines`), error text                                | complete output behind an expand, line count, stderr distinguished                                |
| `edit_diff`         | file path, added and removed lines, hunk content                                      | path, `+A -D`, the hunks themselves                                                               |
| `sub_agent`         | agent type, task description, progress, nested tool calls, result                     | a card per sub-agent: type, description, nested events attributed to it, final result, drill-down |
| `question`          | question text, options with descriptions, recommended option, multi-select, free-text | all of them; answering updates the card                                                           |
| `permission_prompt` | action requested, command or path, choices (allow once / always / deny)               | a card with the same detail and choices, and the decision after                                   |
| `error`             | error message, retry state, cause                                                     | the message verbatim, retry state                                                                 |
| `compaction`        | boundary marker, summary, token counts before and after                               | a boundary card with the summary and counts                                                       |
| `plan_mode`         | plan text, approval request, mode indicator                                           | the plan in full, the mode in the header or status                                                |
| `todos`             | list with per-item status                                                             | the list with statuses, updated in place                                                          |
| `cost_context`      | tokens used, context percentage, cost                                                 | the same values, or "unknown" per AFID-AREQ7                                                      |
| `idle`              | input box empty, completion summary (`Baked for 1s`)                                  | a completed marker with the duration, only where the turn hands control back to the user          |
| `resumed`           | the restored transcript                                                               | the same transcript, same order                                                                   |
| `final_reply`       | assistant message                                                                     | attributed as the assistant's reply, not a thought                                                |

A turn that ends with stop reason `tool_use` hands nothing back: the agent is
about to run the tool, and the native TUI keeps showing it at work. The
activity view shows that turn's end as a turn boundary inside the running
task, with its token counts, and never with the completed marker or success
styling. Only a turn end the native TUI shows as finished (`end_turn`, or a
stop that returns the prompt to the user) is an `idle` moment.

### Checklist format

A checklist is a YAML file beside the scenario, `<scenario>.checklist.yaml`:

```yaml
state: tool_call
moment: after_record 14 # a record index of the .ahr, or a labelled moment
items:
  - id: tool_call.name
    native: 'Bash(' # regex or literal found on the native screen
    activity: 'Bash' # must be found in the activity render
  - id: tool_call.args
    native: 'echo "hello from terminal"'
    activity: 'echo "hello from terminal"'
  - id: tool_call.full_output_reachable
    activity_after: [expand_selected] # key sequence, then match
    activity: 'line 200 of output'
```

The harness first proves each `native` pattern exists on the native screen at
that moment (so a stale checklist fails loudly), then checks `activity` on the
activity render. Fixture-specific volatile text (tmp paths, spinner verbs) is
matched with a regex.

## Surface bindings

- AH TUI: [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md) § Fidelity
  Requirements. Tests run on `DualScenarioRunner`.
- WebUI timeline: [WebUI-PRD.md](WebUI-PRD.md) § Activity timeline fidelity.
  Tests run on the Vitest scenario runner and Playwright.
- Electron renders the WebUI; its tests cover the integration only.

## Coordination

- Task details page layout belongs to the `webui-taskpage` session; this spec
  constrains content, not placement.
- Sub-agent session-state classification belongs to the `needs-input` session;
  the `sub_agent` row here depends on its classifier output being available
  as events.
