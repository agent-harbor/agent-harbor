<!-- Copyright 2025 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# Agent Request Fixtures

This is the **single canonical root** for agent-request fixtures. Each fixture
records one third-party coding agent's **tool definitions** for a specific
version, so we can watch how those definitions evolve. See
[`specs/Public/Agent-Request-Fixtures.md`](../specs/Public/Agent-Request-Fixtures.md)
for the full design.

## Layout

```text
agent-requests/
  {agent}/
    {version}/
      tools.json
```

- **agent** — the agent software (for example `claude-code`, `codex`,
  `opencode`, `gemini`).
- **version** — the agent version at which the tool definitions FIRST appeared
  (a change-point key, for example `2.1.142`, `0.144.0`, or the non-window
  capability fixture `v0.11.1-acp`).
- **tools.json** — the fixture. It is named for what it is: the **canonicalized
  set of tool definitions**, not the volatile request it was extracted from.

## Change-point corpus (rolling window)

For each agent's rolling compatibility window (`nix/agent-versions.nix`), this is
a **change-point corpus**: an archive is committed **only at the versions where
the canonical tool schema first changes**, keyed by that first version — NOT one
archive per version. Consecutive versions with identical canonicalized tools
collapse into a single archive.

A version WITHOUT its own archive **resolves** to the archive at the latest
archived version `<=` it (the schema in effect at that version). The record-arm
resolver `agent_archive_dir_for`
(`tests/e2e-tests/acp-client-runs-scenario/tests/session_file_ahr_agreement.rs`)
does this against the chronological Nix window order.

Invariants are enforced by `scripts/check-agent-archive-coverage.py`
(`just check-agent-archive-coverage`):

- **resolvability** — every in-window version resolves to some archived version
  `<=` it (so the earliest in-window version keeps its own baseline archive);
- **no redundancy** — no two consecutive committed in-window archives share
  identical canonical `tools.json`;
- **no junk** — every directory is a real in-window version or a documented
  allowlist entry (non-window capability-evidence fixtures such as the `-acp`
  adapter captures, OpenCode's `question`-tool history, `gemini-cli/0.40.1`, and
  `qwen/0.14.5`). `cursor` is exempt (client-side tool schema, no wire request).

`scripts/capture-agent-archives.sh` captures on-change: it walks the Nix window
list order (authoritative; not a naive semver sort) and keeps an archive for a
version only when its canonical `tools.json` differs from the previous kept one.

## What a fixture contains

`tools.json` is a JSON array of the agent's tool definitions and nothing else.
The capture pipeline extracts only the `tools`/`functions` entries (each tool's
name, description, and `input_schema`/parameters) and canonicalizes them
deterministically:

- object keys are recursively sorted,
- per-tool `cache_control` decorations are stripped, and
- tools are sorted by their canonical capability name.

The entire request envelope — the `system` prompt, `messages`, sampling
parameters, `anthropic_beta`/cache/metadata/`stream` — is discarded. A fixture
is therefore a **pure function of the tool definitions**: it changes if and only
if a tool's name, description, or schema actually changes.

## Commit rule

**Commit a fixture change only when it represents a real tool-definition change
for that agent version.**

Because the fixture is the canonicalized tool definitions only, the
material-change detection guarantees no other diff is ever produced. So any
unexpected diff is itself a signal — never churn to ignore:

- If the diff reflects a **genuine tool change** (a new/removed tool, or an
  altered name/description/schema), record it: commit the updated `tools.json`,
  and revisit the affected agent-agnostic mappings (for example the
  [Agent Question Automation](../specs/Public/Agent-Question-Automation.md)
  translation table if a question tool changed).
- If the diff appears for a version whose tools you did **not** expect to
  change, treat it as a **canonicalization bug** to fix — do not commit the
  churn.

## Tracked question tools

A specific reason these fixtures exist is to track each supported agent's
**question tool** — the structured mechanism it uses to ask the user a question
— because a change to one of those schemas must prompt a revisit of the
[Agent Question Automation](../specs/Public/Agent-Question-Automation.md)
translation/capability table. The `{agent → question-tool name}` mapping is:

| Agent        | Fixture dir   | Question tool           |
| ------------ | ------------- | ----------------------- |
| Claude Code  | `claude-code` | `AskUserQuestion`       |
| OpenAI Codex | `codex`       | `request_user_input`    |
| Gemini CLI   | `gemini-cli`  | `ask_user`              |
| Cline        | `cline`       | `ask_followup_question` |

Continue, OpenCode(Go), and Aider have **no structured question tool** (policy
gates / plain assistant text / TUI-only), so nothing is tracked for them here.

The mapping and the schema-change check live in
`crates/llm-api-proxy/src/scenario/question_tools.rs`; the verification test
`test_question_tool_schema_tracked_per_agent`
(`crates/llm-api-proxy/tests/question_tool_tracking.rs`) asserts each captured
agent's question tool is present with a schema and that a schema change to a
tracked question tool surfaces as a fixture diff while volatile churn does not.
Agents whose question tool is not yet in the corpus (currently Cline) are
reported as absent rather than silently passing.

## Refreshing fixtures

Fixtures are regenerated from a corpus of recorded agent requests under
`crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/{agent}/{version}/request.json`.
Run the capture command from the repository root:

```bash
just capture-agent-request-fixtures
```

This replays the recorded corpus through the exact canonicalization used by the
runtime capture path and rewrites each `tools.json` **only** when its tool
definitions materially changed. It performs **no provider calls** and is safe to
run in CI; a clean tree after running it means every fixture is up to date.

## Capturing new requests from a live agent (manual / opt-in)

Capturing brand-new requests from a real agent is a manual step and is never run
in CI. Point a real agent at the scenario mock backend with
`--strict-tools-validation` and `FORCE_TOOLS_VALIDATION_FAILURE=1` set; the mock
backend writes the raw request into the recorded corpus above. Then run
`just capture-agent-request-fixtures` to canonicalize it into a `tools.json`
fixture here and commit the result if the diff is a genuine tool-definition
change.
