# Factory.ai “Evaluating Context Compression for AI Agents” — Implications for Agent Harbor

Source: https://factory.ai/news/evaluating-compression

This note summarizes Factory’s argument and evaluation methodology for long-horizon agent memory compression, then maps it to Agent Harbor’s product direction (memory harness + artifacts, time-travel, sandboxed autonomy, multi-OS verification).

## Agent Harbor context (relevant anchors)

- **Durable progress artifacts**: `.status.md` milestone plans and structured JSON progress files to re-ground across sessions.
- **Memory harness thinking**: encode state continuity as explicit, updateable artifacts (see `docs/Agentic-Coding-Memory-Harness-Notes.md`).
- **Auditability**: session recording, command traces, and “what changed” diffs as first-class outputs.
- **Safe long-horizon autonomy**: sandbox profiles + “secure YOLO mode” posture, plus time-travel/rollback when runs go off the rails.
- **Reproducible verification**: run the right tests/linters/benchmarks, ideally across OSes, and persist results as artifacts.

## What the post claims (post-first summary)

### The core problem: context windows break state continuity

- Long-running agent sessions can span **hundreds/thousands of messages** (millions of tokens).
- When the model hits its context limit, “compress the history” becomes inevitable.
- The naive metric (“compress as much as possible”) creates **thrash**: the agent forgets what it did, re-reads files, re-tries dead ends, and burns more tokens overall.
- The post’s framing: optimize **tokens per task**, not tokens per request.

### Traditional summary metrics are wrong for agents

- ROUGE / embedding similarity can reward summaries that *sound* similar while missing the one crucial detail that enables continuation (file path, error message, decision rationale).
- What matters is functional continuation: can an agent keep working without costly re-fetching and re-orientation?

### Their evaluation idea: probe-based “functional quality” tests

At each compression point, ask the agent questions that require details from the truncated span, then grade the answers.

They use four probe types:

- **Recall**: factual retention (e.g., “what was the original error message?”)
- **Artifact**: file tracking (“which files were modified / what changed?”)
- **Continuation**: “what should we do next?”
- **Decision**: “what did we decide and why?”

They grade responses via an LLM judge (GPT‑5.2) using six dimensions (0–5 each):

- **Accuracy** (facts, file paths, code references)
- **Context awareness** (state of conversation)
- **Artifact trail** (awareness of files created/modified, key technical details)
- **Completeness**
- **Continuity** (can proceed without re-fetch)
- **Instruction following**

### Compression methods compared

They compare three production approaches:

1) **Factory**: *anchored iterative summarization* (structured persistent summary with explicit sections; when a span truncates, summarize only the new truncated chunk and merge into the persistent state).

2) **OpenAI**: `/responses/compact` (very high compression ratio, opaque representation optimized for reconstruction fidelity; not human-interpretable).

3) **Anthropic**: built-in Claude SDK compaction (structured summary regenerated *from scratch* each compression; contrasted with Factory’s incremental “merge into persistent summary” update).

### Results (key takeaways)

- Overall score (0–5): **Factory 3.70**, **Anthropic 3.44**, **OpenAI 3.35**.
- Biggest separation is **Accuracy** (Factory 4.04 vs OpenAI 3.43) and **Context awareness** (Factory 4.01 vs Anthropic 3.56).
- **Artifact trail is weak for all methods** (2.19–2.45), implying file/state tracking needs more than “better summarization”.
- Compression ratios are all extreme (98.6%–99.3%). The post argues the marginally higher compression of the OpenAI endpoint is not worth the quality loss, because the re-fetch costs will dominate.

### “What we learned” (their interpretation)

- **Structure matters**: explicit sections act like a checklist that prevents silent drift (especially across repeated compressions).
- **Ratio is the wrong metric**: high compression can be counterproductive if it forces future re-reads.
- **Artifact tracking remains unsolved**: likely needs a dedicated mechanism like a separate artifact index or explicit file-state tracking.
- Probe-based evaluation captures agent effectiveness better than lexical similarity metrics.

## Mapping to Agent Harbor: alignment, gaps, and opportunities

### 1) “Tokens per task” matches our SDD + harness framing

Agent Harbor already optimizes for iterate-test-fix loops. The Factory framing adds a concrete, product-measurable KPI:

- cost/time is dominated by **re-orientation and re-fetching** when memory fails.
- Improving *continuity* can outperform “cheaper requests” in total task cost.

**Actionable AH direction:** treat “tokens per task” (or “tool calls per task” / “re-reads per task”) as a first-class metric in benchmarks and product telemetry.

### 2) Durable artifacts beat narrative summaries (and are easier to audit)

Factory’s anchored iterative summary is conceptually close to our “durable progress artifacts” approach:

- A structured, persistent state updated incrementally is less likely to drift than a fully regenerated narrative.
- It’s also more auditable: you can inspect exactly what the system believes is true (files touched, decisions, next steps).

**Actionable AH direction:** prefer “structured state” artifacts (JSON + sectioned notes) that are *merged forward* rather than regenerated wholesale.

### 3) Artifact trail needs explicit state tracking, not just compaction

Their strongest negative result (everyone scores ~2.2–2.5 on artifact trail) is directly aligned with a known pain point for coding agents:

- Forgetting which files were read/edited causes wasted tool calls and conflicting edits.

**Actionable AH direction:** treat “artifact index” as a separate substrate:

- machine-maintained index of files read/modified + diffs/tests run + results,
- then feed that index into prompts/summaries and expose it in the UI.

This pairs naturally with time-travel (artifact index per snapshot) and audit trails.

### 4) Probe-based evaluation can become an Agent Harbor internal benchmark

The “probe types” map cleanly onto Agent Harbor’s needs:

- **Recall**: error strings, commands, environment constraints
- **Artifact**: exact file paths and changes
- **Continuation**: next-step planning consistent with current repo state
- **Decision**: preserved rationale (why we rejected an approach)

**Actionable AH direction:** build a small “memory regression suite”:

- sample real sessions,
- compress with candidate strategies,
- run probes scored by rubric (or human review initially),
- gate changes to memory/compression on these scores.

## Competitive read (how to interpret this strategically)

- Factory’s work suggests **memory is a product wedge** for agent reliability (and not solved by simple compaction endpoints).
- This is adjacent to Agent Harbor: we are building the **execution substrate** (isolation + reproducibility + time-travel) that makes long-horizon autonomy safe.
- The compression/eval framework is complementary: we can adopt the evaluation method and treat memory artifacts as first-class objects in our harness and UI.

## Practical takeaways to test in Agent Harbor

- Add “tokens-per-task” / “re-fetch rate” style KPIs to our benchmark runs.
- Prefer anchored/iterative updates to structured state over regenerating a full narrative summary each time.
- Maintain an explicit artifact index (files read/changed, commands/tests run, outcomes) separate from the summary text.
- Evaluate memory strategies with probe-based functional checks (recall/artifact/continuation/decision), not ROUGE.
- Treat “artifact trail” as a hard, specialized problem: summary structure helps, but requires dedicated tracking to get near-perfect.

