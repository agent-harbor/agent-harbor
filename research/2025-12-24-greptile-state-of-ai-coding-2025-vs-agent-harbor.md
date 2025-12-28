# Greptile “State of AI Coding 2025” — Implications for Agent Harbor

Source: https://www.greptile.com/state-of-ai-coding-2025

This note summarizes Greptile’s “state of AI coding” report (metrics, ecosystem signals, and model tradeoffs) and maps it to Agent Harbor’s product direction (sandboxed execution, time-travel, multi-agent orchestration, verification-first).

## What the post says (post-first)

Greptile presents a data-backed snapshot of how AI is changing development workflows and the surrounding ecosystem. The report mixes:

- **Internal team velocity metrics** (their data engineering team),
- **ecosystem adoption signals** (package download share),
- **model performance tradeoffs** (latency/throughput/cost),
- and a short list of **research directions** (papers on context, retrieval, agents, prompt optimization).

### 1) Workflow metrics: PRs are larger and denser

From Greptile’s internal data engineering team (March → November 2025):

- **Median PR size**: +33% (57 → 76 lines changed per PR)
- **Lines of code per developer**: +76% (4,450 → 7,839)
- **Medium teams (6–15 devs)**: +89% output (7,005 → 13,227 lines per developer)
- **Median lines changed per file**: +20% (18 → 22)

Interpretation implied by the report: AI tools act as a force multiplier, increasing output and making PRs “denser”.

Important caveat: these are **single-org internal metrics**, and “lines changed” is a noisy proxy for productivity/quality.

### 2) Infrastructure adoption signals (memory, vector DBs, rules, SDKs)

The report uses PyPI + npm monthly downloads (Nov 2025 unless noted):

- **AI memory packages**: “mem0 dominates with 59% market share.”
- **Vector DBs**: “No clear winner”; Weaviate leads at 25%, with several players in the 10–25% range.
- **AI rules files**: “CLAUDE.md leads adoption at 67%”; “Most teams use multiple formats”; “17% of repos use all three formats.” (The report text doesn’t enumerate the other formats in the extracted view.)
- **AI SDK growth (Apr–Nov 2025)**: Anthropic SDK at 43M downloads (8× growth); Pydantic AI 3.7× to 6M.
- **LLMOps**: LiteLLM grows 4× to 41M monthly downloads (Jun–Nov 2025).
- **Provider SDK downloads**: OpenAI leads at 130M; Anthropic grew 1,547× since Apr 2023; Google at 13.6M. OpenAI-to-Anthropic download ratio narrows from 47:1 (Jan 2024) to 4.2:1 (Nov 2025).

### 3) Model “feel” tradeoffs: TTFT vs throughput vs cost

They run models through the “same six test suites” (only TTFT + throughput are described in the extracted text) with shared parameters: temperature 0.2, top_p 1.0, max_tokens 1024, and exponential backoff on 429/5xx.

Key table (TTFT p25/p50/p75; throughput tok/s p25/p50/p75):

- **GPT-5-Codex**: TTFT 3.7/5.0/6.6s; throughput 53/62/73 tok/s
- **GPT-5.1**: TTFT 3.9/5.5/7.6s; throughput 55/62/68 tok/s
- **Claude Sonnet 4.5**: TTFT 1.8/2.0/2.2s; throughput 17/19/21 tok/s
- **Claude Opus 4.5**: TTFT 1.9/2.2/3.0s; throughput 14/18/20 tok/s
- **Gemini 3 Pro**: TTFT 11.8/13.1/14.5s; throughput 4/4/5 tok/s

Their interpretation:

- **TTFT matters for interactive flow**: Anthropic is much faster to first token (<2.5s p50), which can keep devs “in flow”.
- **Throughput matters for long generations / many agents**: OpenAI has the highest sustained throughput in this table.

They also show **cost multipliers** (8k input / 1k output; list pricing as of Dec 15, 2025; normalized to GPT-5 Codex = 1×; no caching/batch discounts):

- GPT-5 Codex: 1.0×
- GPT-5.1: 1.0×
- Gemini 3 Pro: 1.40×
- Claude Sonnet 4.5: 2.00×
- Claude Opus 4.5: 3.30×

### 4) Research directions highlighted (theme-level)

The report briefly summarizes papers in two buckets:

- **Foundational model advances** (efficiency architectures like MoE + KV compression; multimodality; long-context vs RAG evaluations; retrieval at KV-cache level; self-mixture-of-agents).
- **Application-layer innovations** (prompt evolution via traces (GEPA); RL-trained deep research agents with explicit tool/memory control; retrieval that’s distraction-aware; constant-memory long-horizon agents; RL-trained “reason + search” behavior).

Across these, the repeated theme is: **context management and retrieval quality** are core bottlenecks; “more context” is not the same as “better context”.

## Mapping to Agent Harbor

Agent Harbor is positioned around safe long-horizon autonomy (sandbox + isolation), reliability scaffolding (tests-as-spec), and recoverability (time-travel). Greptile’s report suggests where pressure is increasing in real teams.

### 1) Bigger/denser PRs → review + verification become the bottleneck

If AI increases output, the limiting factor shifts to:

- review bandwidth (humans),
- verification depth (tests, integration checks),
- and the ability to localize regressions quickly.

Agent Harbor’s relevance:

- Time-travel + snapshots can reduce the cost of “oops” in big changes by enabling precise rollback/forking.
- Multi-agent parallelism can split work into smaller, verifiable units (feature-by-feature, reviewer agent vs implementer agent).
- Artifact-first workflows (diffs, logs, test results) become crucial as PRs grow.

Product implication: optimize the default workflow for **small, reviewable increments** even when the agent could generate more.

### 2) Rules files adoption → “instructions as code” is the norm

The report reinforces that teams are standardizing on repo-local instruction files (with CLAUDE.md leading in their sample). Agent Harbor already leans into this (`AGENTS.md`/prompt packaging). A practical direction is interoperability: tooling that can read and emit multiple “rules formats” without drift, and that treats instruction bundles as versioned artifacts.

### 3) TTFT vs throughput → harness should choose models by workload

For Agent Harbor’s “secure YOLO mode for hours”:

- The early-stage UX (interactive guidance) benefits from low TTFT.
- Long-running multi-agent tasks and CI-style loops benefit from throughput and cost efficiency.

Product implication: make **latency/throughput/cost** first-class scheduling signals (interactive vs batch), not an afterthought.

### 4) The paper list points to a general direction that favors AH’s substrate

Many highlighted directions (prompt evolution via traces, tool-based agents, constant-memory agents, distraction-aware retrieval) assume:

- repeatable evaluation loops,
- auditable traces,
- controlled environments,
- and strong tooling boundaries.

That’s consistent with Agent Harbor’s “harness-first” thesis: reliability is mostly system-level scaffolding, not a single model capability.

## Competitive read

Greptile is (primarily) a PR review product; the report itself is ecosystem analysis + marketing. The interesting competitive signal is not the report content, but the shift it describes:

- If PRs are growing, **agentic review** and **verification harnesses** become more valuable.
- Agent Harbor can complement review tools by owning the execution environment, reproducibility, and time-travel debugging plane.

## Actionable takeaways for Agent Harbor

- Treat “PRs getting bigger” as a requirement: invest in workflows that enforce **incremental, verifiable changes**, plus diff summaries and structured review artifacts.
- Track model selection by workload: optimize TTFT for interactive sessions and throughput/cost for long-running parallel agents; make the scheduler aware of these tradeoffs.
- Continue treating repo instruction files as first-class (versioned, measurable token budget, cross-format interoperability).
- Use the research theme (“context quality > context size”) to justify product investments in tool search, artifact storage, and retrieval gating rather than unlimited-context fantasies.

