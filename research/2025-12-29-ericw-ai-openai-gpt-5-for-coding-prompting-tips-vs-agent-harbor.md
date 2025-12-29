# Eric Wang tweet: “OpenAI dropped the ultimate masterclass in prompting” (GPT‑5 for Coding) — Implications for Agent Harbor

Source tweet: <https://x.com/ericw_ai/status/2005291660738212154> (Dec 28, 2025)  
Primary artifact: a screenshot titled “GPT‑5 for Coding” containing prompting tips.

Note: The tweet references an OpenAI “prompting guide” and “prompt optimizer”, but those sources were not directly accessible from this environment (HTTP 403), so this note treats the screenshot as the source of truth.

## What the tweet says (tweet-first)

The screenshot claims GPT‑5 has slightly different prompting “gotchas” vs other models, especially in coding workflows. It lists six tips:

### 1) Be precise and avoid conflicting information

Claim: GPT‑5 is better at instruction-following, but can struggle when instructions are vague or conflict (especially across repo rule files like `.cursor/rules` or `AGENTS.md`).

### 2) Use the right reasoning effort

Claim: GPT‑5 always performs some reasoning; choose higher reasoning effort for complex tasks. If it overthinks simple problems, be more specific or use a lower reasoning level (e.g., “medium”/“low”).

### 3) Use XML‑like syntax to structure instructions

Claim: GPT‑5 works well when instructions are structured with XML-ish tags to provide context and constraints. The screenshot gives a small example of “coding guidelines” encoded as a tagged block.

### 4) Avoid overly firm language

Claim: “Firm” directives like “Be THOROUGH” or “Make sure you have the FULL picture” can backfire: GPT‑5 may overdo its natural behavior (e.g., excessive tool calls to gather context).

### 5) Give room for planning and self‑reflection

Claim: For “zero‑to‑one” apps, instructing the model to self‑reflect before building can improve outcomes. The example suggests internal rubric creation and iteration (explicitly “do not show this to the user”).

### 6) Control the eagerness of your coding agent

Claim: GPT‑5 tends to be thorough in context gathering by default. You should be prescriptive about:

- how eager it should be,
- whether to parallelize discovery/tool use,
- a “tool budget”,
- when to check in with the user.

An example `<persistence>` block suggests: don’t ask to confirm assumptions; choose the most reasonable assumption, proceed, and document it afterward.

## Mapping to Agent Harbor

### Strong alignment

**Rule-file interactions are a first-class concern for AH.**  
AH already pushes repo-local instruction files (e.g., `AGENTS.md`) and multi-agent operation. This tweet’s top warning (“avoid conflicting information”) is especially relevant because AH often runs agents across many repos and many tasks where instruction files can diverge.

**“Eagerness control” matches AH’s harness philosophy.**  
AH already invests in preventing long-run failure modes (stuck processes, halting patterns, long-running automation). Prompt-level eagerness controls are a complementary lever:

- prompt-level: set expectations for exploration depth and tool call cadence,
- harness-level: enforce budgets/timeouts and provide structured feedback when stuck.

### Practical AH takeaways (concrete product / harness ideas)

1. **Instruction conflict detection (“rules linter”)**
   - Detect and warn when multiple rule files exist and contain conflicting constraints (or overly broad “be thorough” style directives).
   - Offer a synthesized “effective ruleset” artifact that the agent sees (and the user can review).

2. **Structured task spec templates**
   - Encourage XML-like tagged templates for tasks:
     - `<goal>`, `<constraints>`, `<acceptance_criteria>`, `<repo_context>`, `<tool_budget>`, `<verification>`.
   - This maps well to AH’s existing “tests-as-spec + verification loop” orientation, while reducing ambiguity.

3. **Expose “reasoning effort” as an explicit control**
   - If AH runs GPT‑5-style models with a reasoning-effort knob, make it a first-class per-run setting:
     - default low/medium for routine edits,
     - high for deep refactors / architecture / debugging.

4. **Replace “be thorough” with bounded exploration**
   - Encode the _intent_ of “be thorough” as specific budgets:
     - “Run at most N discovery commands before implementing.”
     - “Only inspect files likely relevant; avoid repo-wide scans unless needed.”

5. **Plan/self-reflect as a harness phase, not a vibe**
   - AH can formalize “planning/self-reflection” into artifacts (plan + risk list + verification checklist), then enforce a verify/run-test step before claiming done.

### What does not map (or needs care)

- “Don’t ask the human to confirm assumptions” can be unsafe in security- or correctness-critical codebases. For AH, a better pattern is:
  - proceed with reasonable assumptions for local details,
  - but require confirmation for boundary decisions (security, destructive operations, API changes).

## Actionable experiments for Agent Harbor

- **Prompt A/B**: Replace “be thorough” language with explicit tool budgets and measure:
  - tool calls count,
  - time to first passing tests,
  - rate of “context sprawl” (repo-wide scanning) vs targeted inspection.
- **Ruleset synthesis**: Generate a single compiled ruleset from multiple instruction sources and measure instruction adherence + reduced conflicts.

## Competitive read

- Not a competitor; it’s “prompting best-practice” guidance (likely derived from OpenAI materials).
- Classification: `workflow/prompting`.
