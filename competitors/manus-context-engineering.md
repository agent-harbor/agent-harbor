# Manus — Context Engineering Notes (Reference)

Sources inspected (fetched `2025-12-13`):

- Tweet linking article (`https://x.com/jonas/status/1997928190698750315`)
- Article: “Context Engineering in Manus” (`https://rlancemartin.github.io/2025/10/15/manus/`)

## Key ideas (context engineering)

- **Manus runs agents in a dedicated sandbox VM** (filesystem + terminal + tools). Typical task ~**50 tool calls**, so raw tool outputs would otherwise bloat context.
- Three primary strategies:
  - **Reduce context**: keep a “full” tool result stored in the sandbox; keep only a **compact representation** (e.g., file path + short pointer) in the LLM context for stale results. When compaction hits diminishing returns, do **schema-based summarization** of the trajectory using full results.
  - **Offload context**: avoid binding huge tool sets; use a **small set (< 20) of atomic tools** (Bash + filesystem ops) and push most actions/results into the sandbox layer. Use shell utilities (`glob`, `grep`) for retrieval instead of loading everything into context.
  - **Isolate context**: sub-agents primarily exist to **split context windows** (not “roles”). A planner assigns tasks to executor sub-agents. For simple tasks, pass only instructions; for complex tasks, share fuller context + shared filesystem. Sub-agents return via a **defined output schema** (with constrained decoding).

## Other harness-relevant points

- **Planning overhead**: they found `todo.md` maintenance consumed ~**1/3 of actions**, and shifted toward a dedicated planner agent instead of constantly updating a todo list in-band.
- **Model routing + KV cache economics**: pick models per task (coding vs multimodal vs math) and lean on provider caching to reduce cost/latency across many turns.
- **“Bitter Lesson” guardrail**: evaluate across model strengths; if stronger models don’t improve, the **harness may be the bottleneck**. Keep the harness adaptable; expect refactors as models improve.

## How we can leverage this in Agent Harbor / SDD

- **Adopt “full vs compact” tool result storage**:
  - Always write raw tool outputs (search results, logs, diffs) to the sandbox FS.
  - Keep only short pointers + a 1–3 line summary in the prompt; rehydrate on-demand via file reads/grep.
- **Schema summaries as a first-class artifact**:
  - When compaction isn’t enough, summarize the trajectory into a stable schema (goal, constraints, decisions, files touched, tests run, open questions, next actions) and store it in-repo (or in the run’s artifact dir).
  - Use this schema summary as the “handoff” object between agents and across context windows.
- **Context isolation via sub-agents / jobs**:
  - Treat sub-agents as “context sharding”: give them a narrow task + explicit output schema; persist results to files and return only the schema.
  - Share full context only when needed (e.g., coordinated multi-file refactors).
- **Toolset minimization & progressive disclosure**:
  - Prefer a small, stable set of tools (bash + filesystem + patch/apply) and make “extra capabilities” discoverable via the filesystem (docs, scripts, CLI wrappers) rather than bound tools.
- **Harness future-proofing**:
  - Regularly run evals across multiple model strengths; if improvements stall, simplify/adjust harness prompts/tools rather than adding more structure.
