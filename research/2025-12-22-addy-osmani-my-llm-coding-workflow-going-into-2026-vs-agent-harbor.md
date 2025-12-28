# Addy Osmani “My LLM coding workflow going into 2026” — Implications for Agent Harbor

Source: https://addyo.substack.com/p/my-llm-coding-workflow-going-into

This note summarizes the workflow Addy is advocating (post-first), then maps it to Agent Harbor (adoptability, gaps, and competitive read).

## Post-first: what Addy is trying to convey

### Core claim

AI coding works best when you apply classic software engineering discipline (specs, small steps, tests, review, version control, automation) and treat the LLM as a powerful pair programmer that still requires direction and oversight.

### The workflow (as described)

1) **Start with a clear plan (specs before code)**
- Use the LLM to iteratively clarify requirements and edge cases, then consolidate into a `spec.md`.
- Generate a step-by-step project plan from the spec and iterate until coherent.

2) **Break work into small, iterative chunks**
- Execute the plan one step at a time (implement → test → fix → proceed).
- Avoid “monolithic” requests that yield inconsistent, duplicated “jumbled mess” outputs.

3) **Provide extensive context and guidance**
- “Context packing”: provide relevant code, docs, constraints, pitfalls, and “what not to do”.
- Mentions tools for context dumps (`gitingest`, `repo2txt`) and MCPs (e.g., Context7).
- Mentions “Skills” as reusable packaged guidance/procedures vs repeated prompting.

4) **Choose the right model; use multiple as needed**
- Swap models when stuck (“model musical chairs”).
- Use multiple models in parallel for cross-checking.

5) **Use AI across the SDLC**
- Uses CLI agents (Claude Code, Codex CLI, Gemini CLI) and async cloud agents (Jules, Copilot Agent).
- Emphasizes they’re not infallible; they need plans/specs and supervision.
- Notes multi-agent orchestration tools (e.g., “Conductor”) but flags the monitoring load.

6) **Keep a human in the loop: verify, test, and review everything**
- LLM output is “over-confident and prone to mistakes”; treat it like junior dev output.
- Testing is a force multiplier: agents excel at fix loops *if* tests exist.
- Do manual review + “AI review” (second model critiques first).
- Mentions browser/runtime debugging integrations (“gives your agent eyes”) via DevTools MCP.

7) **Commit often + use version control as a safety net**
- Frequent commits as “save points”; small commits aid debugging and reversibility.
- Use branches/worktrees to isolate experiments and parallelize safely.

8) **Customize AI behavior with rules and examples**
- Maintain per-project rules files (e.g., `CLAUDE.md`, `GEMINI.md`) and custom instructions.
- Provide examples in-repo to prime style and patterns.
- Use explicit rules like “ask if unsure” to reduce hallucinations.

9) **Embrace automation gates (CI, linters, bots)**
- Strong CI + linters + review bots create fast feedback loops the AI can iterate against.

### Mechanism (why it works)

The workflow turns “vague prompting” into an engineering loop with (a) explicit requirements, (b) bounded scopes per iteration, and (c) objective feedback (tests/linters/CI), while using version control as a reversible checkpoint system.

### Assumptions / failure modes called out

- Without tests and automation, agents will confidently ship broken changes.
- Large-scope codegen leads to inconsistency, duplication, and incoherent architecture.
- Delegating too much without review is how you get “plausible-looking” but fragile systems.

## Mapping to Agent Harbor

### Strong alignment (already central to AH)

- **Specs + tests as primary constraint**: directly mirrors Agent Harbor’s SDD methodology (tests-as-spec, verify continuously).
- **Chunking + iterative loops**: matches our “smallest change + verify” discipline and the time-travel philosophy (don’t restart, intervene precisely).
- **Commit checkpoints**: maps to “auditable history” and time-travel/branching mental model (checkpoints + reversible forks).
- **Parallelism with isolation**: his worktree isolation and multi-agent experiments map cleanly onto AH’s per-task/per-agent isolated workspaces.

### Concrete “ideas we can use” (productizable primitives)

1) **First-class “spec + plan” artifacts per task**
- Make `spec.md`/`plan.md` creation a first-class guided workflow (not just user habit), with optional templates and verification checklist hooks.

2) **Built-in context packaging**
- A native `ah` command that produces a curated “repo bundle” (like `repo2txt`/`gitingest`) using allowlists/ignores and config (so it’s auditable, reproducible, and safe).

3) **Rules files as an explicit, versioned contract**
- We already ship repo-wide instruction via `AGENTS.md` (and a `CLAUDE.md` symlink). Extend this into a clearer “instruction injection pack” concept per agent + per project, with visibility/auditing.

4) **Reviewer agent mode**
- Formalize the “second model reviews first” workflow: launch a review-only agent with access to diffs, test results, and logs; output a structured review report.

5) **Runtime “eyes” integrations**
- Treat “browser/devtools traces” and “system traces” as first-class artifacts that can be captured, attached to the session timeline, and fed back into agent loops.

### Competitive read

- Mostly **complementary**: Addy’s post is workflow guidance, not competing infrastructure.
- Mentions orchestration products (“Conductor”) that may overlap at the **app-layer** (multi-agent UI/workflow), but Agent Harbor’s core differentiation remains **safe execution substrate**:
  - sandboxing + workspace isolation,
  - filesystem snapshots/time-travel forking,
  - cross-platform validation,
  - auditable recordings and artifact trails.

### What we should learn (strategic)

- The “winning” agent workflows are converging on *discipline + feedback loops*, not pure autonomy. Agent Harbor should productize the discipline:
  - make specs/plans/checklists easy,
  - make verification automatic and visible,
  - make rollback/forking cheap and ergonomic,
  - make context packaging and rules injection reproducible and auditable.

### Related posts (from the same Substack archive)

These likely cluster with the same themes and are good candidates for the “agent usage posts” corpus:

- “Conductors to Orchestrators: The Future of Agentic Coding” — https://addyo.substack.com/p/conductors-to-orchestrators-the-future
- “Beyond the 70%: Maximizing the human 30% of AI-assisted coding” — https://addyo.substack.com/p/beyond-the-70-maximizing-the-human
- “Vibe coding is not the same as AI-Assisted engineering.” — https://addyo.substack.com/p/vibe-coding-is-not-the-same-as-ai

