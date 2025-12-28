# Stanford CS230 (Autumn 2025) Lecture 8: “Agents, Prompts, and RAG” — Implications for Agent Harbor

Source (video): https://www.youtube.com/watch?v=k1njvbBmfsw  
Transcript: `research/2025-12-23-stanford-cs230-autumn-2025-lecture-8-agents-prompts-and-rag.transcript.md`

This note summarizes the lecture *on its own terms* (post-first), then maps it to Agent Harbor (what’s reusable, what it implies about harness design, and what we should productize).

## Agent Harbor context (relevant anchors)

- **Secure long-horizon autonomy**: “secure YOLO mode for hours” with sandboxing + anti-halting diagnostics.
- **Time-travel + forking**: rewind to precise moments, branch non-destructively, resume with new instructions.
- **Harness-first reliability**: verification loops (tests/linters/benchmarks) as the operational spec; invest in verifiers.
- **Observability as a primitive**: commands/logs/transcripts/artifacts are first-class outputs; multi-OS runs.
- **Durable memory artifacts**: `.status.md` milestones + continuity/progress artifacts to survive long tasks/compactions.

## Post-first: what the lecture is trying to convey

### Core claim

To build “Beyond LLM” applications, you start from a base model and then **systematically augment it** along a “vertical axis” of techniques: prompting → chains → (sometimes) fine-tuning → RAG → agentic workflows → evals → multi-agent systems. The limiting factor is rarely “model exists”; it’s **control, grounding, context, and debugging**.

### 1) Why “vanilla base model” is insufficient

The lecture frames common failure modes that show up immediately in production:

- **Knowledge gaps / specialization mismatch** (domain-specific tasks need high precision).
- **Staleness / cutoffs** (the world changes faster than model retraining cycles).
- **Control/alignment** is hard (outputs can be unsafe/undesired; “hard to control” examples from social bots).
- **Context window limits + attention limits**:
  - even large windows don’t guarantee “needle in a haystack” recall;
  - long interactions drift; models “lose themselves”.
- **Missing sources** (plain LLMs fabricate citations; many domains require grounding + attribution).

### 2) Prompt engineering as the first optimization layer

Key prompt-level tactics:

- **Specify constraints** (audience, format, length, scope) instead of vague prompts.
- **Role prompting / templates** (“Act as …”) to stabilize style and behavior.
- **Reflection / critique**: draft → self-critique → revise.
- **Few-shot prompting**: align borderline/subjective classifications by providing examples.
- **Chain-of-thought (as instruction)**: encourage step-by-step reasoning to reduce skipped steps.

Two concepts that matter for agent builders:

- **Jagged frontier**: LLMs help dramatically on some tasks and harm on others; “falling asleep at the wheel” happens when humans over-trust output beyond the frontier.
- **Centaurs vs cyborgs**: some workflows delegate large chunks (centaur), others iterate rapidly in tight loops (cyborg). Both exist; product UX should support both.

### 3) “Chaining” (multi-prompt pipelines) to control and debug

The lecture distinguishes:

- **Chain-of-thought** = a single prompt asking for step-by-step reasoning.
- **Chaining** = **multiple prompts** with intermediate outputs passed forward.

Why chaining matters:

- you can **debug and optimize each stage independently**;
- you can attach **intermediate evals** (not only end-to-end success metrics);
- the cost is **latency**, so you trade off quality vs speed.

### 4) Prompt evaluation: from human rating to LLM judges

A practical ladder:

1) Start with humans rating outputs to build intuition.
2) Scale with tooling that runs variants across multiple models.
3) Use **LLM judges** with rubrics:
   - pairwise comparisons,
   - single-answer scoring (1–5),
   - reference-guided scoring with explicit criteria.

Key point: evaluation can compare **models** or compare **prompt variants** on the same model.

### 5) Why the lecture discourages fine-tuning (most of the time)

Reasons given:

- requires labeled data,
- risks overfitting / losing generality,
- time/cost heavy,
- “by the time you’re done, the next base model is out”.

The lecture still allows fine-tuning when repeated high-precision outputs and domain language are critical, but treats it as a later, heavier lever.

### 6) RAG: grounding, sources, and context extension without retraining

RAG is presented as “put on top of the model” to address:

- staleness (update documents instead of retraining),
- hallucinations (ground answers in retrieved docs),
- sourcing (citations/links),
- limited context windows (retrieve only relevant slices).

Baseline “vanilla RAG” pipeline:

- embed documents → store in a **vector database**,
- embed the user query,
- retrieve nearest documents (distance metric),
- construct a prompt template:
  - answer using the provided docs,
  - say “I don’t know” if not present,
  - optionally return page/chapter/line citations.

Two “RAG gets harder in practice” notes:

- **Chunking / hierarchical indexing** (document-level + chapter-level vectors) to improve retrieval and citation precision.
- **HyDE** (Hypothetical Document Embeddings): generate a “fake” answer document from the query, embed it, and use that embedding for retrieval because it is more “document-shaped” than the short query.

The lecture also flags an ongoing debate: if context windows become “infinite”, is RAG obsolete? It argues RAG likely remains relevant due to **latency** and **search-like narrowing**.

### 7) Agentic workflows: prompts + tools + memory (not RL “agents”)

Following Andrew Ng’s framing, “agentic workflows” are defined as **multi-step workflows** that combine:

- prompts,
- tools/APIs/resources,
- memory/context management.

The “paradigm shift” the lecture emphasizes:

- LLM software is **fuzzy**; it breaks in more ways and is easier to attack.
- You must decide what should be **deterministic** (and lock it down) vs fuzzy (and guardrail it).
- Experimentation becomes cheaper, encouraging more throwaway prototypes (but this can degrade quality if not disciplined).

Memory model (high-level):

- **working/core memory** for frequently used details,
- **archival/long-term memory** for infrequently accessed details (slower/cheaper),
- memory is “not solved”; it’s hard.

Autonomy spectrum:

- **least autonomous**: hardcode steps,
- **semi-autonomous**: hardcode tools, let model decide steps,
- **most autonomous**: agent can create tools/code and decide steps.

### 8) MCP as tool integration scaling (with security caveats)

The lecture introduces Anthropic’s Model Context Protocol (MCP) as a way to avoid bespoke per-API integrations by placing a system in the middle and enabling “agent-to-agent” style communication (discover requirements through back-and-forth).

It explicitly acknowledges:

- MCP doesn’t remove the need for docs/updates,
- security risk depends on what data the MCP exposes and how it authenticates.

### 9) Evals for agentic workflows: objective vs subjective, component vs end-to-end

The eval case study emphasizes:

- start with **manual error analysis** on real traces,
- build **component evals** (tools, extraction correctness, formatting),
- add **end-to-end metrics** (user satisfaction),
- separate:
  - **objective** checks (can be coded),
  - **subjective** checks (human or LLM judges),
  - **quantitative** metrics (success rate, latency),
  - **qualitative** analysis (hallucinations, tone mismatches).

One blunt claim: **LLM traces are essential**; without traces it’s hard to debug multi-step systems.

### 10) Multi-agent workflows: parallelism + specialization

Multi-agent is positioned as useful when:

- work can run **in parallel**,
- specialized agents are easier to **debug** and can be **reused** across teams.

Interaction patterns:

- flat vs hierarchical,
- “orchestrator agent” as the user-facing interface, delegating to specialized agents.

### 11) “What’s next” (trends)

The closing segment calls out:

- possible LLM scaling slowdowns (plateau) vs continued progress via compute/energy,
- **architecture search** as a path to new leaps,
- **multi-modality** as a general capability amplifier,
- future systems combining multiple learning paradigms (supervised/unsupervised/RL/prompting/RAG),
- rapid method churn (“half-life of skill is low”): optimize for breadth + fast re-learning.

## Mapping to Agent Harbor: alignment and opportunities

### Strong alignment (this is basically our thesis)

- **Debuggability requires artifacts**: “LLM traces are essential” maps directly to AH session recording + time-travel timelines.
- **Chaining ↔ time-travel**: step boundaries + intermediate outputs are exactly what snapshots and replay make inspectable and fixable.
- **Deterministic vs fuzzy**: AH’s “secure YOLO mode” posture is the guardrail layer required for high-autonomy tool use.
- **Evals as the loop**: the lecture’s eval taxonomy mirrors AH’s tests-as-spec approach; multi-OS runs extend “evals” to OS-specific reality.
- **Multi-agent parallelism**: the lecture’s multi-agent justification matches AH’s “spawn dozens of isolated agents” positioning.

### What we should productize (concrete AH primitives)

1) **First-class traces tied to workflow steps**
- Treat “prompt chain stages” as explicit, inspectable units: inputs, outputs, tools, latency, cost, and verifier results.

2) **Eval harness for agentic workflows**
- Support objective checks (scripts/tests) + subjective checks (LLM judges with rubrics) as configurable verifiers.
- Make “component vs end-to-end” eval reporting a standard artifact per run.

3) **Memory tiers as durable artifacts**
- Encode “working vs archival” memory in explicit files (or structured stores) with provenance and time-travel compatibility.
- Keep compaction/summary steps auditable and reversible.

4) **RAG as a safe, inspectable context layer**
- For code and docs retrieval, treat retrieval results as *untrusted input* and attach citations/paths so humans/agents can verify grounding.

5) **MCP integration with security posture**
- MCP fits AH as a standardized “tools/resources” interface, but needs explicit auth boundaries, logging, and injection-resistant prompt framing.

### Competitive read

This lecture is not a competitor, but it highlights adjacent product categories that overlap with “agentic engineering”:

- RAG + vector DB infrastructure (indexing/retrieval/citations),
- prompt testing/eval platforms,
- LLM observability/tracing stacks,
- multi-agent orchestration frameworks.

AH’s wedge remains infrastructure-level: **safe execution + reproducibility + intervention UX**, with verifiers and traces as first-class citizens.

## What to do with this in our “agent usage posts” research project

Tag this as a “foundational synthesis” source for:

- `prompting` (templates, reflection, few-shot),
- `workflow decomposition` (chaining, debugability),
- `context/memory` (working vs archival, drift),
- `rag` (grounding + citations; chunking/HyDE),
- `evals` (objective/subjective; component/end-to-end; judges + rubrics),
- `observability` (traces),
- `multi-agent` (parallelism, hierarchical orchestration),
- `security` (fuzzy software needs guardrails; tools/MCP auth).

