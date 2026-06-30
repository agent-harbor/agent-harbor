---
title: Agent Request Fixtures (Tool-Definition Tracking)
status: Draft
last_updated: 2026-06-30
---

# Agent Request Fixtures (Tool-Definition Tracking)

## Summary

Agent Harbor keeps **git-tracked example requests** captured from third-party agents so we can
see how each agent's **tool definitions** (the `tools`/`functions` array, including the
question/ask tool this campaign cares about) evolve across agent versions. These fixtures are
the research vehicle for designing agent-agnostic features like the
[`agentQuestion`](Agent-Question-Automation.md) event.

In practice the infrastructure has been underdeveloped and noisy: fixtures live in **several
scattered directories**, and the "should we re-record this example?" check **refreshes the
file on almost every run** even when the tool definitions did not change — leaving developers
(and agents) unsure whether the churn is meaningful or should be committed. This spec defines
what the fixtures are _for_, fixes the refresh-detection so a fixture changes **iff the tool
definitions materially change**, and consolidates the storage.

## Goals

- State the single purpose: a fixture records a third-party agent's **tool definitions** for a
  given version, and is re-recorded **only** when those definitions materially change.
- Make the captured artifact and the staleness comparison a function of the **tool definitions
  only** — not the volatile request envelope (system prompt, sampling params, message history,
  ordering).
- Consolidate the scattered `agent-requests/` directories into one canonical location with a
  single capture command and clear commit guidance.

## Non-Goals

- The runtime AHR LLM-request capture pipeline (token usage, event fusion) — that is a
  different path ([`LLM-Request-Capture.md`](LLM-Request-Capture.md),
  [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)); these fixtures are a dev-time tool-definition
  record produced by the scenario mock backend, not by the AHR pipeline.
- The scenario format itself — see [`Scenario-Format.md`](Scenario-Format.md).

## Current Reality (what exists, and the flaw)

- **Scattered fixtures.** Captured requests live under multiple `agent-requests/` roots —
  e.g. `crates/llm-api-proxy/agent-requests/{agent}/{version}/request.json`,
  `crates/ah-tui/agent-requests/claude-code/*/request.json`, a top-level
  `agent-requests/codex/*/request.json`, and
  `tests/e2e-tests/acp-client-runs-scenario/agent-requests/codex/*/request.json`. This is the
  "various directories" churn developers see.
- **Capture/refresh path.** `save_agent_request` in
  `crates/llm-api-proxy/src/scenario/mod.rs` (≈`:932-1023`) writes a fixture, driven by the
  scenario mock backend under `--strict-tools-validation` (with
  `FORCE_TOOLS_VALIDATION_FAILURE=1`); the base dir comes from
  `LLM_API_PROXY_AGENT_REQUESTS_DIR` (unset ⇒ repo). It writes only if the parsed existing
  file differs (`existing_value == stable_content` at ≈`:1006`).
- **The flaw.** The only normalization is a 4-field denylist
  `MASKED_REQUEST_FIELDS = [messages, metadata, max_tokens, stream]` (≈`:903-911`), removed
  shallowly from the top level. Crucially the **`system` prompt is not masked** — and it
  embeds highly dynamic context (current date, cwd, git status, environment), so the saved
  fixture differs on essentially every capture even when the `tools` array is byte-identical.
  There is also **no key/array-order canonicalization**, and other volatile fields
  (`temperature`, `top_p`, `tool_choice`, `thinking`, `anthropic_beta`, `cache_control`, …)
  pass through. Net: the fixture is rewritten constantly, producing meaningless diffs.
- **The building blocks for the fix already exist.** `DeclaredTools::from_request_payload`
  and `tool_entry_name` (`crates/llm-api-proxy/src/scenario/tool_profiles.rs` ≈`:2409`,
  `:2421`) extract just the tool entries (handling both Anthropic/Responses `name` and
  chat-completions `function.name` shapes); `canonical_capability_name` (≈`:2504`) collapses
  alias renames. `save_agent_request` simply does not use them today.

## Design

### A fixture is the canonicalized tool definitions

The fixture content — and the staleness comparison — is the **canonicalized set of tool
definitions**, nothing else:

1. **Extract** only the tool definitions from the captured request (reuse
   `DeclaredTools`/`tool_entry_name`), keeping each tool's full schema (name + description +
   `input_schema`/parameters), discarding the request envelope (`system`, `messages`,
   sampling params, beta/cache flags, metadata, stream).
2. **Canonicalize** deterministically: sort the tools by canonical tool name
   (`canonical_capability_name`, so alias renames don't reorder), recursively sort object
   keys, and strip per-tool volatile decorations (`cache_control` markers). Serialize the
   canonical form pretty-printed.
3. **Compare & write only on a material change**: diff the canonicalized tool definitions
   against the recorded fixture; rewrite **iff** they differ. Because `system`, sampling
   params, ordering, and caching are gone, the fixture changes **only** when a tool's name,
   description, or schema actually changes — exactly the intended semantics.

This makes every committed diff meaningful: a changed fixture _is_ a changed third-party tool
definition, which is precisely the signal this campaign (and `agentQuestion` design) wants to
watch.

### Consolidated storage & capture

- **One canonical root** for fixtures (single `agent-requests/` location), keyed by
  `{agent}/{version}/tools.json` (the file is the canonical tool-definition set, so name it
  for what it is). Migrate the scattered copies into it; tests that must write to a scratch
  location keep using `LLM_API_PROXY_AGENT_REQUESTS_DIR` pointed at a temp dir.
- **One capture command** (a `just` target) that runs the scenario mock backend in capture
  mode against a recorded/scripted exchange and updates the canonical fixtures. Capturing from
  live agents stays a manual, opt-in step (no provider calls in CI).
- **Commit guidance, stated in the fixture dir's README**: commit a fixture change **only**
  when it represents a real tool-definition change for that agent version; the material-change
  detection guarantees no other diff is produced, so an unexpected diff is itself a signal
  (either a genuine tool change to record, or a bug in canonicalization to fix — never
  "ignore the churn").

## Relationship to Agent Question Automation

These fixtures are how we keep the [`agentQuestion`](Agent-Question-Automation.md) per-agent
mapping honest: the question tools (Claude `AskUserQuestion`, Codex `request_user_input`,
Gemini `ask_user`, Cline `ask_followup_question`, …) appear in the captured tool definitions,
so a change to any of their schemas surfaces as a fixture diff and prompts us to revisit the
`agentQuestion` translation/capability table. Capturing and tracking these question tools is a
deliverable of the Agent-Question-Automation initiative, built on the fixed infrastructure
here.

## Cross-References

- [`Agent-Question-Automation.md`](Agent-Question-Automation.md) — consumes these fixtures to
  track agents' question tools.
- [`Scenario-Format.md`](Scenario-Format.md) — the scenario mock backend that produces fixtures.
- [`LLM-Request-Capture.md`](LLM-Request-Capture.md), [`AHR-Event-Fusion.md`](AHR-Event-Fusion.md)
  — the distinct runtime capture pipeline (not the fixture source).
